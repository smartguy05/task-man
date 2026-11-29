//! Processes tab: an expandable tree of Apps / Background / System sections,
//! with aggregate rows for multi-process apps and systemd units.
//!
//! Rows are stable GObjects updated in place (only visible cells refresh,
//! via the `changed` signal). The tree only changes shape when processes
//! start/exit or groups form/dissolve.
use adw::prelude::*;
use gtk::gio;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};
use tm_core::{
    group::{classify, Section},
    process::ProcessSample,
};

use crate::fmt::bytes as human_bytes;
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
fn sync(store: &gio::ListStore, desired: &[Node]) {
    let want: HashSet<String> = desired.iter().map(|n| n.row().id.clone()).collect();
    let mut have = HashSet::new();
    let mut i = store.n_items();
    while i > 0 {
        i -= 1;
        let id = store.item(i).and_downcast::<Node>().map(|n| n.row().id.clone()).unwrap_or_default();
        if !want.contains(&id) || !have.insert(id) { store.remove(i); }
    }
    let missing: Vec<Node> = desired.iter().filter(|n| !have.contains(&n.row().id)).cloned().collect();
    if !missing.is_empty() { store.extend_from_slice(&missing); }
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
    filter: gtk::CustomFilter,
    search: gtk::SearchEntry,
    selection: gtk::SingleSelection,
}

impl ProcessesPage {
    pub fn new(mem_total_kib: u64) -> Self {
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
        let descending = Rc::new(Cell::new(true));
        let cols = vec![
            Col { title: "Name", width: 0, numeric: false, tree: true,
                text: Box::new(|r| r.name.clone()), heat: Box::new(|_| None),
                cmp: Box::new(|a, b| cmp_ci(&a.name, &b.name)) },
            Col { title: "PID", width: 80, numeric: true, tree: false,
                text: Box::new(|r| if r.pid == 0 { String::new() } else { r.pid.to_string() }), heat: Box::new(|_| None),
                cmp: Box::new(|a, b| a.pid.cmp(&b.pid)) },
            Col { title: "CPU", width: 90, numeric: true, tree: false,
                text: Box::new(|r| format!("{:.1}%", r.cpu)), heat: Box::new(|r| Some(r.cpu / 100.0)),
                cmp: Box::new(|a, b| f64_cmp(a.cpu, b.cpu)) },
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
        let cv_sorter = view.sorter().and_downcast::<gtk::ColumnViewSorter>().expect("ColumnViewSorter");
        {
            let d = descending.clone();
            cv_sorter.connect_changed(move |s, _| d.set(s.primary_sort_order() == gtk::SortType::Descending));
        }
        for c in cols { add_column(&view, c, descending.clone()); }

        let sorter = view.sorter();
        let sorted = gtk::SortListModel::new(Some(tree), Some(gtk::TreeListRowSorter::new(sorter.clone())));
        let selection = gtk::SingleSelection::new(Some(sorted));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        view.set_model(Some(&selection));
        if let Some(col) = view.columns().item(2).and_downcast::<gtk::ColumnViewColumn>() {
            view.sort_by_column(Some(&col), gtk::SortType::Descending);
        }

        let end = gtk::Button::with_label("End task");
        end.add_css_class("destructive-action");
        end.set_sensitive(false);
        let selected_node = |s: &gtk::SingleSelection| s.selected_item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item()).and_downcast::<Node>();
        selection.connect_selection_changed({
            let end = end.clone();
            move |s, _, _| end.set_sensitive(selected_node(s).is_some_and(|n| n.row().kind != Kind::Section))
        });
        let sel = selection.clone();
        end.connect_clicked(move |b| {
            let Some(n) = selected_node(&sel) else { return };
            let pids: Vec<u32> = match n.row().kind {
                Kind::Leaf => vec![n.row().pid],
                Kind::Group => n.children().map(|c| (0..c.n_items())
                    .filter_map(|i| c.item(i).and_downcast::<Node>().map(|x| x.row().pid)).collect()).unwrap_or_default(),
                Kind::Section => vec![],
            };
            let mut first_err = None;
            for pid in pids {
                // SAFETY: plain kill(2); failure (e.g. EPERM) is reported to the user.
                if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0 && first_err.is_none() {
                    first_err = Some(format!("PID {pid}: {}", std::io::Error::last_os_error()));
                }
            }
            if let Some(msg) = first_err {
                let dlg = adw::AlertDialog::new(Some("Couldn't end task"), Some(&msg));
                dlg.add_response("ok", "OK");
                dlg.present(Some(b));
            }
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
        Self {
            widget: page.upcast(), sections, groups: Default::default(), leaves: Default::default(),
            apps: Default::default(), my_uid, sorter, filter, search, selection,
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
        let selected = self.selection.selected_item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item());

        // 1. Bucket processes by (section, group key).
        let mut buckets: HashMap<(u8, String), (tm_core::group::Classification, Vec<&ProcessSample>)> = HashMap::new();
        for s in samples.iter() {
            let c = classify(&s.raw.cgroup, self.my_uid);
            buckets.entry((c.section as u8, c.key.clone())).or_insert_with(|| (c, Vec::new())).1.push(s);
        }

        let mut leaves = self.leaves.borrow_mut();
        let mut groups = self.groups.borrow_mut();
        let mut seen_leaves = HashSet::new();
        let mut seen_groups = HashSet::new();
        let mut top: Vec<Vec<Node>> = vec![Vec::new(); 3];

        let mut leaf_for = |s: &ProcessSample, name: String, icon: Option<gio::Icon>, section: u8| -> Node {
            let pid = s.raw.pid;
            seen_leaves.insert(pid);
            let io = s.read_bps + s.write_bps;
            let upd = |r: &mut Row| {
                r.cpu = s.cpu_percent; r.rss_kib = s.raw.rss_kib; r.io_bps = io; r.threads = s.raw.threads;
                r.section = section; r.icon = icon.clone();
                if r.name != name { r.name = name.clone(); }
            };
            match leaves.get(&pid) {
                Some(n) => { n.update(upd); n.clone() }
                None => {
                    let n = Node::new(Row { kind: Kind::Leaf, id: format!("p:{pid}"), pid, cmdline: s.raw.cmdline.clone(), ..Default::default() });
                    n.update(upd);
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
                let (cpu, rss, io, threads) = members.iter().fold((0.0, 0, 0.0, 0), |a, s| {
                    (a.0 + s.cpu_percent, a.1 + s.raw.rss_kib, a.2 + s.read_bps + s.write_bps, a.3 + s.raw.threads)
                });
                let label = format!("{display} ({})", members.len());
                g.update(|r| {
                    r.cpu = cpu; r.rss_kib = rss; r.io_bps = io; r.threads = threads; r.icon = icon.clone();
                    if r.name != label { r.name = label.clone(); }
                });
                sync(&g.children().expect("group store"), &kids);
                top[sec as usize].push(g);
            }
        }

        // 2. Section children + header counts.
        for (i, sec) in self.sections.iter().enumerate() {
            sync(&sec.children().expect("section store"), &top[i]);
            let title = format!("{} ({})", Section::ALL[i].title(), top[i].len());
            sec.update(|r| if r.name != title { r.name = title.clone() });
        }
        leaves.retain(|pid, _| seen_leaves.contains(pid));
        groups.retain(|id, _| seen_groups.contains(id));
        drop((leaves, groups));

        // 3. Re-sort (and re-filter while a search is active, as membership may change).
        if !self.search.text().is_empty() { self.filter.changed(gtk::FilterChange::Different); }
        if let Some(s) = &self.sorter { s.changed(gtk::SorterChange::Different); }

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
