//! Details tab: flat process table with per-process actions.
use crate::fmt::bytes;
use crate::procops::{ProcActions, Targets};
use crate::settings::Settings;
use crate::table::*;
use adw::prelude::*;
use gtk::{gio, glib};
use std::{cell::RefCell, collections::{HashMap, HashSet}, rc::Rc};
use tm_core::{process::{clk_tck, ProcessSample}, users::Users};

fn state_label(c: char) -> &'static str {
    match c {
        'R' => "Running",
        'S' | 'I' => "Sleeping",
        'D' => "Disk sleep",
        'T' | 't' => "Stopped",
        'Z' => "Zombie",
        'X' | 'x' => "Dead",
        _ => "Unknown",
    }
}

fn hms(secs: f64) -> String {
    let s = secs as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

pub struct DetailsPage {
    pub widget: gtk::Widget,
    store: gio::ListStore,
    index: RefCell<HashMap<u32, Node>>,
    actions: ProcActions,
    users: Users,
    tck: f64,
    sorter: Option<gtk::Sorter>,
    selection: gtk::SingleSelection,
    /// Only read by the UI tests (to inspect column visibility).
    #[cfg_attr(not(test), allow(dead_code))]
    view: gtk::ColumnView,
}

impl DetailsPage {
    pub fn new(mem_total_kib: u64, cpu_count: usize, settings: Rc<RefCell<Settings>>) -> Self {
        let mem_total = mem_total_kib.max(1) as f64;
        let store = gio::ListStore::new::<Node>();

        let search = gtk::SearchEntry::builder().placeholder_text("Search name, PID or user").hexpand(true).build();
        let sc = search.clone();
        let filter = gtk::CustomFilter::new(move |o| {
            let q = sc.text().to_lowercase();
            q.is_empty() || {
                let r = node_of(o).row();
                r.name.to_lowercase().contains(&q) || r.user.to_lowercase().contains(&q)
                    || r.pid.to_string().contains(&q) || r.cmdline.to_lowercase().contains(&q)
            }
        });
        let f = filter.clone();
        search.connect_search_changed(move |_| f.changed(gtk::FilterChange::Different));
        let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter));

        let view = gtk::ColumnView::builder().show_row_separators(false).build();
        view.add_css_class("proc-view");
        let flat = |title, width, numeric, text: TextFn, heat: HeatFn, cmp: CmpFn| {
            Col { title, width, numeric, tree: false, text, heat, cmp }
        };
        let cols = vec![
            flat("Name", 0, false, Box::new(|r| r.name.clone()), Box::new(|_| None), Box::new(|a, b| a.name_lc.cmp(&b.name_lc))),
            flat("PID", 80, true, Box::new(|r| r.pid.to_string()), Box::new(|_| None), Box::new(|a, b| a.pid.cmp(&b.pid))),
            flat("Status", 100, false, Box::new(|r| state_label(r.state).into()), Box::new(|_| None), Box::new(|a, b| a.state.cmp(&b.state))),
            flat("User", 110, false, Box::new(|r| r.user.clone()), Box::new(|_| None), Box::new(|a, b| a.user.cmp(&b.user))),
            flat("CPU", 80, true, Box::new(|r| format!("{:.1}%", r.cpu)), Box::new(|r| Some(r.cpu / 100.0)), Box::new(|a, b| f64_cmp(a.cpu, b.cpu))),
            flat("CPU time", 90, true, Box::new(|r| hms(r.cpu_secs)), Box::new(|_| None), Box::new(|a, b| f64_cmp(a.cpu_secs, b.cpu_secs))),
            flat("GPU", 70, true, Box::new(|r| format!("{:.0}%", r.gpu)), Box::new(|r| Some(r.gpu / 100.0)), Box::new(|a, b| f64_cmp(a.gpu, b.gpu))),
            flat("Memory", 100, true, Box::new(|r| bytes(r.rss_kib as f64 * 1024.0)), Box::new(move |r| Some(r.rss_kib as f64 / mem_total)), Box::new(|a, b| a.rss_kib.cmp(&b.rss_kib))),
            flat("Threads", 80, true, Box::new(|r| r.threads.to_string()), Box::new(|_| None), Box::new(|a, b| a.threads.cmp(&b.threads))),
            flat("Nice", 70, true, Box::new(|r| r.nice.to_string()), Box::new(|_| None), Box::new(|a, b| a.nice.cmp(&b.nice))),
            flat("Command line", 0, false, Box::new(|r| r.cmdline.clone()), Box::new(|_| None), Box::new(|a, b| a.cmdline.cmp(&b.cmdline))),
        ];
        let descending = sort_direction(&view);
        for c in cols { add_column(&view, c, descending.clone()); }

        // ----- column chooser (the Name column always stays) -----
        let chooser = gtk::Box::new(gtk::Orientation::Vertical, 2);
        chooser.set_margin_top(6); chooser.set_margin_bottom(6); chooser.set_margin_start(6); chooser.set_margin_end(6);
        for col in view.columns().iter::<glib::Object>().filter_map(|c| c.ok()).filter_map(|c| c.downcast::<gtk::ColumnViewColumn>().ok()) {
            let title = col.title().map(|t| t.to_string()).unwrap_or_default();
            // The Name column can never be hidden, even if a hand-edited settings file says so.
            col.set_visible(title == "Name" || !settings.borrow().details_hidden.contains(&title));
            let check = gtk::CheckButton::with_label(&title);
            check.set_active(col.is_visible());
            if title == "Name" { check.set_sensitive(false); }
            let settings = settings.clone();
            check.connect_toggled(move |c| {
                col.set_visible(c.is_active());
                let mut s = settings.borrow_mut();
                s.details_hidden.retain(|h| h != &title);
                if !c.is_active() { s.details_hidden.push(title.clone()); }
                if let Err(e) = s.save() { eprintln!("task-man: couldn't save settings: {e}"); }
            });
            chooser.append(&check);
        }
        let columns_btn = gtk::MenuButton::builder().label("Columns").popover(&gtk::Popover::builder().child(&chooser).build()).build();

        let sorter = view.sorter();
        let sorted = gtk::SortListModel::new(Some(filtered), sorter.clone());
        let selection = gtk::SingleSelection::new(Some(sorted));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        view.set_model(Some(&selection));
        // Like Windows, start sorted by name (see ProcessesPage::new for why not by CPU).
        if let Some(col) = view.columns().item(0).and_downcast::<gtk::ColumnViewColumn>() {
            view.sort_by_column(Some(&col), gtk::SortType::Ascending);
        }

        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // ----- actions on the selected process (shared with the Processes tab) -----
        let selected: Targets = {
            let sel = selection.clone();
            Rc::new(move || sel.selected_item().and_downcast::<Node>().map(|n| { let r = n.row(); vec![(r.pid, r.start_time)] }).unwrap_or_default())
        };
        let actions = ProcActions::install(&page, selected, cpu_count);
        let more = gtk::MenuButton::builder().label("More").menu_model(&ProcActions::menu()).sensitive(false).build();
        let end = gtk::Button::with_label("End task");
        end.add_css_class("destructive-action");
        end.set_sensitive(false);
        end.set_action_name(Some("proc.end"));
        selection.connect_selection_changed({
            let (end, more) = (end.clone(), more.clone());
            move |s, _, _| { let any = s.selected_item().is_some(); end.set_sensitive(any); more.set_sensitive(any); }
        });

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.set_margin_top(12); bar.set_margin_bottom(8); bar.set_margin_start(16); bar.set_margin_end(16);
        let title = gtk::Label::new(Some("Details"));
        title.add_css_class("page-title");
        bar.append(&title);
        bar.append(&search);
        bar.append(&columns_btn);
        bar.append(&more);
        bar.append(&end);
        page.append(&bar);
        page.append(&gtk::ScrolledWindow::builder().child(&view).vexpand(true).build());

        Self { widget: page.upcast(), store, index: RefCell::new(HashMap::new()), actions, users: Users::load(), tck: clk_tck() as f64, sorter, selection, view }
    }

    pub fn update(&self, samples: &[ProcessSample]) {
        let selected = self.selection.selected_item().and_downcast::<Node>();
        let mut index = self.index.borrow_mut();
        let mut added = Vec::new();
        let mut dirty = false;
        let mut alive = HashSet::with_capacity(samples.len());
        self.actions.set_tree(samples);
        for s in samples {
            let pid = s.raw.pid;
            alive.insert(pid);
            let upd = |r: &mut Row| {
                r.cpu = s.cpu_percent; r.rss_kib = s.raw.rss_kib; r.threads = s.raw.threads;
                r.state = s.raw.state; r.nice = s.raw.nice; r.gpu = s.gpu_percent; r.gpu_vram_kib = s.gpu_vram_kib; r.cpu_secs = s.raw.cpu_ticks as f64 / self.tck;
                if r.name != s.raw.name { r.name = s.raw.name.clone(); }
            };
            match index.get(&pid) {
                Some(n) => dirty |= n.update(upd),
                None => {
                    let n = Node::new(Row {
                        kind: Kind::Leaf, id: format!("p:{pid}"), pid, start_time: s.raw.start_time, cmdline: s.raw.cmdline.to_string(),
                        user: self.users.name(s.raw.uid), ..Default::default()
                    });
                    n.update(upd);
                    index.insert(pid, n.clone());
                    added.push(n);
                }
            }
        }
        index.retain(|pid, n| {
            let keep = alive.contains(pid);
            if !keep { dirty = true; if let Some(pos) = self.store.find(n) { self.store.remove(pos); } }
            keep
        });
        if !added.is_empty() { dirty = true; self.store.extend_from_slice(&added); }
        // New rows are inserted in order by the sort model; only re-sort if values moved a row.
        if dirty && let Some(s) = &self.sorter && !is_sorted(&self.selection, s) { s.changed(gtk::SorterChange::Different); }

        if let Some(sel) = selected
            && self.selection.selected_item().and_downcast::<Node>().as_ref() != Some(&sel) {
                let pos = (0..self.selection.n_items()).find(|&i| self.selection.item(i).and_downcast::<Node>().as_ref() == Some(&sel));
                if let Some(p) = pos { self.selection.set_selected(p); }
            }
    }
}

#[cfg(test)]
impl DetailsPage {
    /// `(name, user)` of every visible row.
    pub(crate) fn rows(&self) -> Vec<(String, String)> {
        (0..self.selection.n_items()).filter_map(|i| {
            let n = self.selection.item(i).and_downcast::<Node>()?;
            let r = n.row();
            Some((r.name.clone(), r.user.clone()))
        }).collect()
    }
}

#[cfg(test)]
impl DetailsPage {
    /// Titles of the columns currently shown.
    pub(crate) fn visible_columns(&self) -> Vec<String> {
        self.view.columns().iter::<glib::Object>().filter_map(|c| c.ok()?.downcast::<gtk::ColumnViewColumn>().ok())
            .filter(|c| c.is_visible()).filter_map(|c| c.title().map(|t| t.to_string())).collect()
    }
}
