//! Processes tab: an expandable tree of Apps / Background / System sections,
//! with aggregate rows for multi-process apps and systemd units.
//!
//! Rows are stable GObjects updated in place (only visible cells refresh,
//! via the `changed` signal). The tree only changes shape when processes
//! start/exit or groups form/dissolve.
use adw::prelude::*;
use gtk::gio;
#[cfg(test)]
use gtk::glib;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};
use tm_core::{
    group::{classify, Section},
    process::ProcessSample,
};

use crate::fmt::bytes as human_bytes;
use crate::procops::{ProcActions, Targets};
use crate::table::*;

fn matches(n: &Node, q: &str) -> bool {
    let r = n.row();
    match r.kind {
        Kind::Section => true,
        Kind::Leaf => r.name.to_lowercase().contains(q) || r.cmdline.to_lowercase().contains(q),
        Kind::Group => {
            r.name.to_lowercase().contains(q)
                || n.children().is_some_and(|c| {
                    (0..c.n_items()).any(|i| c.item(i).and_downcast::<Node>().is_some_and(|ch| matches(&ch, q)))
                })
        }
    }
}

/// Make `store` contain exactly the `desired` nodes (by id), touching nothing else.
fn sync(store: &gio::ListStore, desired: &[Node]) -> bool {
    let mut changed = false;
    let want: HashSet<String> = desired.iter().map(|n| n.row().id.clone()).collect();
    let mut have = HashSet::new();
    let mut i = store.n_items();
    while i > 0 {
        i -= 1;
        let id = store.item(i).and_downcast::<Node>().map(|n| n.row().id.clone()).unwrap_or_default();
        if !want.contains(&id) || !have.insert(id) { store.remove(i); changed = true; }
    }
    let missing: Vec<Node> = desired.iter().filter(|n| !have.contains(&n.row().id)).cloned().collect();
    if !missing.is_empty() { store.extend_from_slice(&missing); changed = true; }
    changed
}

type AppInfo = (String, Option<gio::Icon>);

pub struct ProcessesPage {
    pub widget: gtk::Widget,
    sections: Vec<Node>,
    groups: RefCell<HashMap<String, Node>>,
    leaves: RefCell<HashMap<u32, Node>>,
    apps: RefCell<HashMap<String, AppInfo>>,
    my_uid: u32,
    sorter: Option<gtk::Sorter>,
    /// The sorter the (flattened) tree is actually ordered by, for `is_sorted`.
    row_sorter: gtk::Sorter,
    filter: gtk::CustomFilter,
    search: gtk::SearchEntry,
    selection: gtk::SingleSelection,
    actions: ProcActions,
    /// Only used by the UI tests (to change the sort column).
    #[cfg_attr(not(test), allow(dead_code))]
    view: gtk::ColumnView,
}

fn selected_node(s: &gtk::SingleSelection) -> Option<Node> {
    s.selected_item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item()).and_downcast::<Node>()
}

impl ProcessesPage {
    pub fn new(mem_total_kib: u64, cpu_count: usize) -> Self {
        let mem_total = mem_total_kib.max(1) as f64;
        let sections: Vec<Node> = Section::ALL.iter().map(|s| Node::new(Row {
            kind: Kind::Section, id: format!("s:{}", *s as u8), section: *s as u8, name: s.title().into(), ..Default::default()
        })).collect();
        let root = gio::ListStore::new::<Node>();
        root.extend_from_slice(&sections);

        let search = gtk::SearchEntry::builder().placeholder_text("Type a name to search").hexpand(true).build();
        let sc = search.clone();
        let filter = gtk::CustomFilter::new(move |o| {
            let q = sc.text().to_lowercase();
            q.is_empty() || matches(node_of(o), &q)
        });
        let f = filter.clone();
        search.connect_search_changed(move |_| f.changed(gtk::FilterChange::Different));

        let fc = filter.clone();
        let tree = gtk::TreeListModel::new(root, false, false, move |o| {
            let children = node_of(o).children()?;
            Some(gtk::FilterListModel::new(Some(children), Some(fc.clone())).upcast())
        });
        // Sections start expanded (they have no children yet, so indexes don't shift).
        for i in 0..tree.n_items() {
            if let Some(r) = tree.row(i) { r.set_expanded(true); }
        }

        let view = gtk::ColumnView::builder().show_row_separators(false).build();
        view.add_css_class("proc-view");
        let descending = sort_direction(&view);
        let cols = vec![
            Col { title: "Name", width: 0, numeric: false, tree: true,
                text: Box::new(|r| r.name.clone()), heat: Box::new(|_| None),
                cmp: Box::new(|a, b| a.name_lc.cmp(&b.name_lc)) },
            Col { title: "PID", width: 80, numeric: true, tree: false,
                text: Box::new(|r| if r.pid == 0 { String::new() } else { r.pid.to_string() }), heat: Box::new(|_| None),
                cmp: Box::new(|a, b| a.pid.cmp(&b.pid)) },
            Col { title: "CPU", width: 90, numeric: true, tree: false,
                text: Box::new(|r| format!("{:.1}%", r.cpu)), heat: Box::new(|r| Some(r.cpu / 100.0)),
                cmp: Box::new(|a, b| f64_cmp(a.cpu, b.cpu)) },
            Col { title: "GPU", width: 70, numeric: true, tree: false,
                text: Box::new(|r| format!("{:.0}%", r.gpu)), heat: Box::new(|r| Some(r.gpu / 100.0)),
                cmp: Box::new(|a, b| f64_cmp(a.gpu, b.gpu)) },
            Col { title: "Memory", width: 110, numeric: true, tree: false,
                text: Box::new(|r| human_bytes(r.rss_kib as f64 * 1024.0)), heat: Box::new(move |r| Some(r.rss_kib as f64 / mem_total)),
                cmp: Box::new(|a, b| a.rss_kib.cmp(&b.rss_kib)) },
            Col { title: "Disk", width: 110, numeric: true, tree: false,
                text: Box::new(|r| format!("{}/s", human_bytes(r.io_bps))), heat: Box::new(|r| Some(r.io_bps / (100.0 * 1024.0 * 1024.0))),
                cmp: Box::new(|a, b| f64_cmp(a.io_bps, b.io_bps)) },
            Col { title: "Threads", width: 80, numeric: true, tree: false,
                text: Box::new(|r| r.threads.to_string()), heat: Box::new(|_| None),
                cmp: Box::new(|a, b| a.threads.cmp(&b.threads)) },
            Col { title: "Command line", width: 0, numeric: false, tree: false,
                text: Box::new(|r| r.cmdline.clone()), heat: Box::new(|_| None),
                cmp: Box::new(|a, b| a.cmdline.cmp(&b.cmdline)) },
        ];
        // Track the sort direction *before* the sort model connects to the sorter.
        // Right-click: select the row under the pointer, then show the actions menu.
        let selection_cell: Rc<RefCell<Option<gtk::SingleSelection>>> = Rc::default();
        let popover = gtk::PopoverMenu::from_model(Some(&ProcActions::menu()));
        popover.set_parent(&view);
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        let context: ContextFn = {
            let (cell, popover, view) = (selection_cell.clone(), popover.clone(), view.clone());
            Rc::new(move |pos, cell_widget, x, y| {
                let Some(sel) = cell.borrow().clone() else { return };
                let node = sel.item(pos).and_downcast::<gtk::TreeListRow>().and_then(|r| r.item()).and_downcast::<Node>();
                if node.is_none_or(|n| n.row().kind == Kind::Section) { return; }
                sel.set_selected(pos);
                let p = cell_widget.compute_point(&view, &gtk::graphene::Point::new(x as f32, y as f32)).unwrap_or_else(|| gtk::graphene::Point::new(x as f32, y as f32));
                popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(p.x() as i32, p.y() as i32, 1, 1)));
                popover.popup();
            })
        };
        for c in cols { add_column_with(&view, c, descending.clone(), Some(context.clone())); }

        let sorter = view.sorter();
        let row_sorter = gtk::TreeListRowSorter::new(sorter.clone());
        let sorted = gtk::SortListModel::new(Some(tree), Some(row_sorter.clone()));
        let selection = gtk::SingleSelection::new(Some(sorted));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        *selection_cell.borrow_mut() = Some(selection.clone());
        view.set_model(Some(&selection));
        // Like Windows, start sorted by name; click the CPU header to find the busy ones.
        // (A CPU-descending default made rows leap across the whole list whenever a process's
        // usage flickered from 0, which was the main per-second UI cost.)
        if let Some(col) = view.columns().item(0).and_downcast::<gtk::ColumnViewColumn>() {
            view.sort_by_column(Some(&col), gtk::SortType::Ascending);
        }

        let end = gtk::Button::with_label("End task");
        end.add_css_class("destructive-action");
        end.set_sensitive(false);
        end.set_action_name(Some("proc.end"));
        selection.connect_selection_changed({
            let end = end.clone();
            move |s, _, _| end.set_sensitive(selected_node(s).is_some_and(|n| n.row().kind != Kind::Section))
        });

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.set_margin_top(12); bar.set_margin_bottom(8); bar.set_margin_start(16); bar.set_margin_end(16);
        let title = gtk::Label::new(Some("Processes"));
        title.add_css_class("page-title");
        bar.append(&title);
        bar.append(&search);
        bar.append(&end);

        let scroll = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&bar);
        page.append(&scroll);
        // SAFETY: getuid has no preconditions.
        let my_uid = unsafe { libc::getuid() };
        let selected: Targets = {
            let sel = selection.clone();
            Rc::new(move || match selected_node(&sel) {
                Some(n) => match n.row().kind {
                    Kind::Leaf => { let r = n.row(); vec![(r.pid, r.start_time)] }
                    // An app/service group: every process in it.
                    Kind::Group => n.children().map(|c| (0..c.n_items())
                        .filter_map(|i| c.item(i).and_downcast::<Node>().map(|x| { let r = x.row(); (r.pid, r.start_time) })).collect()).unwrap_or_default(),
                    Kind::Section => vec![],
                },
                None => vec![],
            })
        };
        let actions = ProcActions::install(&page, selected, cpu_count);
        Self {
            widget: page.upcast(), sections, groups: Default::default(), leaves: Default::default(),
            apps: Default::default(), my_uid, sorter, row_sorter: row_sorter.upcast(), filter, search, selection, actions, view,
        }
    }

    /// Display name + icon for a desktop app id (cached).
    fn app_info(&self, id: &str) -> AppInfo {
        if let Some(a) = self.apps.borrow().get(id) { return a.clone(); }
        let by_id = |i: &str| gio::DesktopAppInfo::new(&format!("{i}.desktop"));
        let info = by_id(id).or_else(|| by_id(&id.to_lowercase())).or_else(|| {
            gio::DesktopAppInfo::search(id).into_iter().flatten().find_map(|d| gio::DesktopAppInfo::new(&d))
        });
        let res = match info {
            Some(i) => (i.name().to_string(), i.icon()),
            None => (id.to_string(), None),
        };
        self.apps.borrow_mut().insert(id.to_string(), res.clone());
        res
    }

    /// Reconcile the tree with a fresh sample.
    pub fn update(&self, samples: &[ProcessSample]) {
        self.actions.set_tree(samples);
        let selected = self.selection.selected_item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item());

        // 1. Bucket processes by (section, group key).
        let mut buckets: HashMap<(u8, String), (tm_core::group::Classification, Vec<&ProcessSample>)> = HashMap::new();
        for s in samples.iter() {
            let mut c = classify(&s.raw.cgroup, self.my_uid);
            // Different app ids can be the same application (e.g. a Chrome installed two ways):
            // group apps by their display name so they merge.
            if let Some(id) = &c.app_id { c.key = format!("app:{}", self.app_info(id).0); }
            buckets.entry((c.section as u8, c.key.clone())).or_insert_with(|| (c, Vec::new())).1.push(s);
        }

        let mut leaves = self.leaves.borrow_mut();
        let mut groups = self.groups.borrow_mut();
        let dirty = std::cell::Cell::new(false); // did anything the sort depends on change?
        let mut seen_leaves = HashSet::new();
        let mut seen_groups = HashSet::new();
        let mut top: Vec<Vec<Node>> = vec![Vec::new(); 3];

        let mut leaf_for = |s: &ProcessSample, name: String, icon: Option<gio::Icon>, section: u8| -> Node {
            let pid = s.raw.pid;
            seen_leaves.insert(pid);
            let io = s.read_bps + s.write_bps;
            let upd = |r: &mut Row| {
                r.cpu = s.cpu_percent; r.rss_kib = s.raw.rss_kib; r.io_bps = io; r.threads = s.raw.threads;
                r.gpu = s.gpu_percent; r.gpu_vram_kib = s.gpu_vram_kib;
                r.section = section; r.icon = icon.clone();
                if r.name != name { r.name = name.clone(); }
            };
            match leaves.get(&pid) {
                Some(n) => { if n.update(upd) { dirty.set(true); } n.clone() }
                None => {
                    let n = Node::new(Row { kind: Kind::Leaf, id: format!("p:{pid}"), pid, start_time: s.raw.start_time, cmdline: s.raw.cmdline.to_string(), ..Default::default() });
                    n.update(upd);
                    dirty.set(true);
                    leaves.insert(pid, n.clone());
                    n
                }
            }
        };

        for ((sec, key), (cls, members)) in buckets {
            let (display, icon) = match &cls.app_id {
                Some(id) => self.app_info(id),
                None => (cls.label.clone(), None),
            };
            if members.len() == 1 {
                // A lone process is shown directly; apps use their friendly name.
                let s = members[0];
                let name = if cls.app_id.is_some() { display } else { s.raw.name.clone() };
                top[sec as usize].push(leaf_for(s, name, icon, sec));
            } else {
                let gid = format!("g:{sec}:{key}");
                seen_groups.insert(gid.clone());
                let kids: Vec<Node> = members.iter().map(|s| leaf_for(s, s.raw.name.clone(), None, sec)).collect();
                let g = groups.entry(gid.clone()).or_insert_with(|| {
                    Node::new(Row { kind: Kind::Group, id: gid.clone(), section: sec, ..Default::default() })
                }).clone();
                let (cpu, rss, io, threads, gpu) = members.iter().fold((0.0, 0, 0.0, 0, 0.0), |a, s| {
                    (a.0 + s.cpu_percent, a.1 + s.raw.rss_kib, a.2 + s.read_bps + s.write_bps, a.3 + s.raw.threads, a.4 + s.gpu_percent)
                });
                let label = format!("{display} ({})", members.len());
                if g.update(|r| {
                    r.cpu = cpu; r.rss_kib = rss; r.io_bps = io; r.threads = threads; r.icon = icon.clone();
                    r.gpu = gpu.min(100.0);
                    if r.name != label { r.name = label.clone(); }
                }) { dirty.set(true); }
                if sync(&g.children().expect("group store"), &kids) { dirty.set(true); }
                top[sec as usize].push(g);
            }
        }

        // 2. Section children + header counts.
        for (i, sec) in self.sections.iter().enumerate() {
            if sync(&sec.children().expect("section store"), &top[i]) { dirty.set(true); }
            let title = format!("{} ({})", Section::ALL[i].title(), top[i].len());
            sec.update(|r| if r.name != title { r.name = title.clone() });
        }
        let before = (leaves.len(), groups.len());
        leaves.retain(|pid, _| seen_leaves.contains(pid));
        groups.retain(|id, _| seen_groups.contains(id));
        if before != (leaves.len(), groups.len()) { dirty.set(true); }
        drop((leaves, groups));

        // 3. Re-sort (and re-filter while a search is active, as membership may change).
        if !self.search.text().is_empty() { self.filter.changed(gtk::FilterChange::Different); }
        // Re-sort only if a changed value actually put a row out of order (cheap linear check).
        if dirty.get() && let Some(s) = &self.sorter && !is_sorted(&self.selection, &self.row_sorter) { s.changed(gtk::SorterChange::Different); }

        // 4. Keep the selection on the same node if the sort moved it.
        if let Some(sel) = selected {
            let cur = self.selection.selected_item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item());
            if cur.as_ref() != Some(&sel) {
                let pos = (0..self.selection.n_items()).find(|&i| {
                    self.selection.item(i).and_downcast::<gtk::TreeListRow>().and_then(|r| r.item()).as_ref() == Some(&sel)
                });
                if let Some(p) = pos { self.selection.set_selected(p); }
            }
        }
    }
}

/// Test hooks: let UI tests inspect and drive the page without a visible window.
#[cfg(test)]
impl ProcessesPage {
    pub(crate) fn seed_app(&self, id: &str, name: &str) {
        self.apps.borrow_mut().insert(id.into(), (name.into(), None));
    }
    /// `(depth, name)` of every visible row, top to bottom.
    pub(crate) fn rows(&self) -> Vec<(u32, String)> {
        (0..self.selection.n_items()).filter_map(|i| {
            let r = self.selection.item(i).and_downcast::<gtk::TreeListRow>()?;
            Some((r.depth(), r.item().and_downcast::<Node>()?.row().name.clone()))
        }).collect()
    }
    pub(crate) fn expand_all(&self) {
        // Expanding inserts rows below, so walk by index until nothing new appears.
        let mut i = 0;
        while i < self.selection.n_items() {
            if let Some(r) = self.selection.item(i).and_downcast::<gtk::TreeListRow>() && r.is_expandable() { r.set_expanded(true); }
            i += 1;
        }
    }
    /// Sort by the column with this title.
    pub(crate) fn sort_by(&self, title: &str, descending: bool) {
        let col = self.view.columns().iter::<glib::Object>().filter_map(|c| c.ok()?.downcast::<gtk::ColumnViewColumn>().ok())
            .find(|c| c.title().is_some_and(|t| t == title)).expect("column");
        self.view.sort_by_column(Some(&col), if descending { gtk::SortType::Descending } else { gtk::SortType::Ascending });
    }
    pub(crate) fn search(&self, q: &str) {
        self.search.set_text(q);
        self.filter.changed(gtk::FilterChange::Different);
    }
}
