//! Details tab: flat process table with per-process actions.
use crate::fmt::bytes;
use crate::table::*;
use adw::prelude::*;
use gtk::{gio, glib};
use std::{cell::RefCell, collections::{HashMap, HashSet}, rc::Rc};
use tm_core::{actions, process::{clk_tck, ProcessSample}, users::Users};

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

/// Tell the user an action failed (permission problems are the common case).
fn report(parent: &impl IsA<gtk::Widget>, what: &str, err: &std::io::Error) {
    let hint = if err.kind() == std::io::ErrorKind::PermissionDenied {
        "\n\nYou don't have permission to do this to that process (raising priority and acting on other users' processes need administrator rights)."
    } else { "" };
    let dlg = adw::AlertDialog::new(Some(what), Some(&format!("{err}{hint}")));
    dlg.add_response("ok", "OK");
    dlg.present(Some(parent));
}

pub struct DetailsPage {
    pub widget: gtk::Widget,
    store: gio::ListStore,
    index: RefCell<HashMap<u32, Node>>,
    tree: Rc<RefCell<Vec<(u32, u32)>>>,
    users: Users,
    tck: f64,
    sorter: Option<gtk::Sorter>,
    selection: gtk::SingleSelection,
}

impl DetailsPage {
    pub fn new(mem_total_kib: u64, cpu_count: usize) -> Self {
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
        let flat = |title, width, numeric, text: Box<dyn Fn(&Row) -> String>, heat: Box<dyn Fn(&Row) -> Option<f64>>, cmp: Box<dyn Fn(&Row, &Row) -> std::cmp::Ordering>| {
            Col { title, width, numeric, tree: false, text, heat, cmp }
        };
        let cols = vec![
            flat("Name", 0, false, Box::new(|r| r.name.clone()), Box::new(|_| None), Box::new(|a, b| cmp_ci(&a.name, &b.name))),
            flat("PID", 80, true, Box::new(|r| r.pid.to_string()), Box::new(|_| None), Box::new(|a, b| a.pid.cmp(&b.pid))),
            flat("Status", 100, false, Box::new(|r| state_label(r.state).into()), Box::new(|_| None), Box::new(|a, b| a.state.cmp(&b.state))),
            flat("User", 110, false, Box::new(|r| r.user.clone()), Box::new(|_| None), Box::new(|a, b| a.user.cmp(&b.user))),
            flat("CPU", 80, true, Box::new(|r| format!("{:.1}%", r.cpu)), Box::new(|r| Some(r.cpu / 100.0)), Box::new(|a, b| f64_cmp(a.cpu, b.cpu))),
            flat("CPU time", 90, true, Box::new(|r| hms(r.cpu_secs)), Box::new(|_| None), Box::new(|a, b| f64_cmp(a.cpu_secs, b.cpu_secs))),
            flat("Memory", 100, true, Box::new(|r| bytes(r.rss_kib as f64 * 1024.0)), Box::new(move |r| Some(r.rss_kib as f64 / mem_total)), Box::new(|a, b| a.rss_kib.cmp(&b.rss_kib))),
            flat("Threads", 80, true, Box::new(|r| r.threads.to_string()), Box::new(|_| None), Box::new(|a, b| a.threads.cmp(&b.threads))),
            flat("Nice", 70, true, Box::new(|r| r.nice.to_string()), Box::new(|_| None), Box::new(|a, b| a.nice.cmp(&b.nice))),
            flat("Command line", 0, false, Box::new(|r| r.cmdline.clone()), Box::new(|_| None), Box::new(|a, b| a.cmdline.cmp(&b.cmdline))),
        ];
        let unused = Rc::new(std::cell::Cell::new(false)); // only tree sections need the sort direction
        for c in cols { add_column(&view, c, unused.clone()); }

        let sorter = view.sorter();
        let sorted = gtk::SortListModel::new(Some(filtered), sorter.clone());
        let selection = gtk::SingleSelection::new(Some(sorted));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        view.set_model(Some(&selection));
        if let Some(col) = view.columns().item(4).and_downcast::<gtk::ColumnViewColumn>() {
            view.sort_by_column(Some(&col), gtk::SortType::Descending);
        }

        let tree: Rc<RefCell<Vec<(u32, u32)>>> = Default::default();
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // ----- actions on the selected process -----
        let selected = {
            let sel = selection.clone();
            Rc::new(move || sel.selected_item().and_downcast::<Node>().map(|n| n.row().pid))
        };
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, f: Rc<dyn Fn(u32) -> std::io::Result<()>>, what: &'static str| {
            let a = gio::SimpleAction::new(name, None);
            let (selected, page) = (selected.clone(), page.clone());
            a.connect_activate(move |_, _| {
                if let Some(pid) = selected() {
                    if let Err(e) = f(pid) { report(&page, what, &e); }
                }
            });
            group.add_action(&a);
        };
        add("end", Rc::new(actions::end_task), "Couldn't end task");
        add("kill", Rc::new(actions::force_kill), "Couldn't force-kill process");
        add("suspend", Rc::new(actions::suspend), "Couldn't suspend process");
        add("resume", Rc::new(actions::resume), "Couldn't resume process");
        {
            let tree = tree.clone();
            add("end-tree", Rc::new(move |pid| {
                // Children first, so a parent can't respawn them mid-way.
                let mut first_err = None;
                for p in actions::tree_pids(&tree.borrow(), pid).into_iter().rev() {
                    if let Err(e) = actions::end_task(p) { first_err.get_or_insert(e); }
                }
                first_err.map_or(Ok(()), Err)
            }), "Couldn't end process tree");
        }
        {
            let prio = gio::SimpleAction::new("priority", Some(glib::VariantTy::INT32));
            let (selected, page) = (selected.clone(), page.clone());
            prio.connect_activate(move |_, v| {
                let (Some(pid), Some(nice)) = (selected(), v.and_then(|v| v.get::<i32>())) else { return };
                if let Err(e) = actions::set_nice(pid, nice) { report(&page, "Couldn't change priority", &e); }
            });
            group.add_action(&prio);
        }
        {
            let aff = gio::SimpleAction::new("affinity", None);
            let (selected, page) = (selected.clone(), page.clone());
            aff.connect_activate(move |_, _| {
                if let Some(pid) = selected() { affinity_dialog(&page, pid, cpu_count); }
            });
            group.add_action(&aff);
        }
        page.insert_action_group("proc", Some(&group));

        let prio_menu = gio::Menu::new();
        for (label, nice) in [("High (−10)", -10), ("Above normal (−5)", -5), ("Normal (0)", 0), ("Below normal (5)", 5), ("Low (10)", 10)] {
            prio_menu.append(Some(label), Some(&format!("proc.priority({nice})")));
        }
        let menu = gio::Menu::new();
        let ends = gio::Menu::new();
        ends.append(Some("End process tree"), Some("proc.end-tree"));
        ends.append(Some("Force kill"), Some("proc.kill"));
        menu.append_section(None, &ends);
        let run = gio::Menu::new();
        run.append(Some("Suspend"), Some("proc.suspend"));
        run.append(Some("Resume"), Some("proc.resume"));
        menu.append_section(None, &run);
        let tune = gio::Menu::new();
        tune.append_submenu(Some("Set priority"), &prio_menu);
        tune.append(Some("Set affinity…"), Some("proc.affinity"));
        menu.append_section(None, &tune);

        let more = gtk::MenuButton::builder().label("More").menu_model(&menu).sensitive(false).build();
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
        bar.append(&more);
        bar.append(&end);
        page.append(&bar);
        page.append(&gtk::ScrolledWindow::builder().child(&view).vexpand(true).build());

        Self { widget: page.upcast(), store, index: RefCell::new(HashMap::new()), tree, users: Users::load(), tck: clk_tck() as f64, sorter, selection }
    }

    pub fn update(&self, samples: &[ProcessSample]) {
        let selected = self.selection.selected_item().and_downcast::<Node>();
        let mut index = self.index.borrow_mut();
        let mut added = Vec::new();
        let mut alive = HashSet::with_capacity(samples.len());
        let mut tree = self.tree.borrow_mut();
        tree.clear();
        for s in samples {
            let pid = s.raw.pid;
            alive.insert(pid);
            tree.push((pid, s.raw.ppid));
            let upd = |r: &mut Row| {
                r.cpu = s.cpu_percent; r.rss_kib = s.raw.rss_kib; r.threads = s.raw.threads;
                r.state = s.raw.state; r.nice = s.raw.nice; r.cpu_secs = s.raw.cpu_ticks as f64 / self.tck;
                if r.name != s.raw.name { r.name = s.raw.name.clone(); }
            };
            match index.get(&pid) {
                Some(n) => n.update(upd),
                None => {
                    let n = Node::new(Row {
                        kind: Kind::Leaf, id: format!("p:{pid}"), pid, cmdline: s.raw.cmdline.clone(),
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
            if !keep { if let Some(pos) = self.store.find(n) { self.store.remove(pos); } }
            keep
        });
        if !added.is_empty() { self.store.extend_from_slice(&added); }
        if let Some(s) = &self.sorter { s.changed(gtk::SorterChange::Different); }

        if let Some(sel) = selected {
            if self.selection.selected_item().and_downcast::<Node>().as_ref() != Some(&sel) {
                let pos = (0..self.selection.n_items()).find(|&i| self.selection.item(i).and_downcast::<Node>().as_ref() == Some(&sel));
                if let Some(p) = pos { self.selection.set_selected(p); }
            }
        }
    }
}

fn affinity_dialog(parent: &gtk::Box, pid: u32, cpu_count: usize) {
    let current = match actions::get_affinity(pid) {
        Ok(c) => c,
        Err(e) => return report(parent, "Couldn't read CPU affinity", &e),
    };
    let n = cpu_count.max(current.iter().max().map_or(0, |m| m + 1));
    let grid = gtk::Grid::builder().column_spacing(14).row_spacing(6).halign(gtk::Align::Center).build();
    let boxes: Vec<gtk::CheckButton> = (0..n).map(|c| {
        let b = gtk::CheckButton::with_label(&format!("CPU {c}"));
        b.set_active(current.contains(&c));
        grid.attach(&b, (c % 4) as i32, (c / 4) as i32, 1, 1);
        b
    }).collect();
    let dlg = adw::AlertDialog::new(Some("Processor affinity"), Some(&format!("Which logical processors may PID {pid} run on?")));
    dlg.set_extra_child(Some(&grid));
    dlg.add_response("cancel", "Cancel");
    dlg.add_response("apply", "Apply");
    dlg.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    let parent2 = parent.clone();
    dlg.connect_response(Some("apply"), move |_, _| {
        let chosen: Vec<usize> = boxes.iter().enumerate().filter(|(_, b)| b.is_active()).map(|(i, _)| i).collect();
        if let Err(e) = actions::set_affinity(pid, &chosen) { report(&parent2, "Couldn't set affinity", &e); }
    });
    dlg.present(Some(parent));
}
