//! Startup apps tab: XDG autostart entries with enable/disable.
use crate::table::*;
use adw::prelude::*;
use gtk::gio;
use std::{cell::Cell, cell::RefCell, collections::{HashMap, HashSet}, rc::Rc};
use tm_core::autostart::{self, Source, StartupEntry};

fn desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').filter(|s| !s.is_empty()).map(String::from).collect()
}

fn load() -> Vec<StartupEntry> {
    let (user, system) = autostart::default_dirs();
    let d = desktops();
    autostart::list(&user, &system, &d.iter().map(String::as_str).collect::<Vec<_>>())
}

pub fn build() -> gtk::Widget {
    let store = gio::ListStore::new::<Node>();
    let index: Rc<RefCell<HashMap<String, Node>>> = Rc::default();

    let search = gtk::SearchEntry::builder().placeholder_text("Search startup apps").hexpand(true).build();
    let sc = search.clone();
    let filter = gtk::CustomFilter::new(move |o| {
        let q = sc.text().to_lowercase();
        q.is_empty() || { let r = node_of(o).row(); r.name.to_lowercase().contains(&q) || r.cmdline.to_lowercase().contains(&q) }
    });
    let f = filter.clone();
    search.connect_search_changed(move |_| f.changed(gtk::FilterChange::Different));
    let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter));

    let view = gtk::ColumnView::builder().show_row_separators(false).build();
    view.add_css_class("proc-view");
    let col = |title, width, tree, text: Box<dyn Fn(&Row) -> String>, cmp: Box<dyn Fn(&Row, &Row) -> std::cmp::Ordering>| {
        Col { title, width, numeric: false, tree, text, heat: Box::new(|_| None), cmp }
    };
    let unused = Rc::new(Cell::new(false));
    for c in [
        col("Name", 260, true, Box::new(|r| r.name.clone()), Box::new(|a, b| cmp_ci(&a.name, &b.name))),
        col("Status", 100, false, Box::new(|r| r.status.clone()), Box::new(|a, b| a.status.cmp(&b.status))),
        col("Source", 90, false, Box::new(|r| r.startup.clone()), Box::new(|a, b| a.startup.cmp(&b.startup))),
        col("Command", 0, false, Box::new(|r| r.cmdline.clone()), Box::new(|a, b| a.cmdline.cmp(&b.cmdline))),
    ] { add_column(&view, c, unused.clone()); }
    let sorter = view.sorter();
    let selection = gtk::SingleSelection::new(Some(gtk::SortListModel::new(Some(filtered), sorter.clone())));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);
    view.set_model(Some(&selection));
    if let Some(c) = view.columns().item(0).and_downcast::<gtk::ColumnViewColumn>() {
        view.sort_by_column(Some(&c), gtk::SortType::Ascending);
    }

    let toggle = gtk::Button::with_label("Disable");
    toggle.set_sensitive(false);
    let title = gtk::Label::new(Some("Startup apps"));
    title.add_css_class("page-title");
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_margin_top(12); bar.set_margin_bottom(4); bar.set_margin_start(16); bar.set_margin_end(16);
    bar.append(&title);
    bar.append(&search);
    bar.append(&toggle);
    let note = gtk::Label::builder().label("Applications that start when you log in. Changes take effect at your next login.")
        .halign(gtk::Align::Start).margin_start(16).margin_bottom(8).build();
    note.add_css_class("dim");

    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.append(&bar);
    page.append(&note);
    page.append(&gtk::ScrolledWindow::builder().child(&view).vexpand(true).build());

    let selected = { let s = selection.clone(); move || s.selected_item().and_downcast::<Node>() };
    let sync_button = {
        let (toggle, sel) = (toggle.clone(), selected.clone());
        Rc::new(move || {
            let n = sel();
            toggle.set_sensitive(n.is_some());
            toggle.set_label(if n.as_ref().is_some_and(|n| n.row().active) { "Disable" } else { "Enable" });
        })
    };
    selection.connect_selection_changed({ let s = sync_button.clone(); move |_, _, _| s() });

    let refresh: Rc<dyn Fn()> = {
        let (store, index, sorter, sync) = (store.clone(), index.clone(), sorter.clone(), sync_button.clone());
        Rc::new(move || {
            reconcile(&store, &mut index.borrow_mut(), load());
            if let Some(s) = &sorter { s.changed(gtk::SorterChange::Different); }
            sync();
        })
    };
    toggle.connect_clicked({
        let (sel, refresh, page) = (selected.clone(), refresh.clone(), page.clone());
        move |_| {
            let Some(n) = sel() else { return };
            let (file, enable) = { let r = n.row(); (r.id.clone(), !r.active) };
            let (user, system) = autostart::default_dirs();
            if let Err(e) = autostart::set_enabled(&user, &system, &file, enable) {
                let dlg = adw::AlertDialog::new(Some("Couldn't change startup app"), Some(&e.to_string()));
                dlg.add_response("ok", "OK");
                dlg.present(Some(&page));
            }
            refresh();
        }
    });
    page.connect_map({ let r = refresh.clone(); move |_| r() });
    page.upcast()
}

fn reconcile(store: &gio::ListStore, index: &mut HashMap<String, Node>, entries: Vec<StartupEntry>) {
    let mut added = Vec::new();
    let mut alive = HashSet::new();
    for e in entries {
        alive.insert(e.file.clone());
        let upd = |r: &mut Row| {
            r.name = e.name.clone();
            r.cmdline = e.exec.clone();
            r.desc = e.comment.clone();
            r.active = e.enabled;
            r.status = if e.enabled { "Enabled" } else { "Disabled" }.into();
            r.startup = if e.source == Source::User { "User" } else { "System" }.into();
            r.icon = e.icon.as_deref().and_then(|i| gio::Icon::for_string(i).ok());
        };
        match index.get(&e.file) {
            Some(n) => { n.update(upd); }
            None => {
                let n = Node::new(Row { kind: Kind::Leaf, id: e.file.clone(), ..Default::default() });
                n.update(upd);
                index.insert(e.file.clone(), n.clone());
                added.push(n);
            }
        }
    }
    index.retain(|f, n| {
        let keep = alive.contains(f);
        if !keep { if let Some(pos) = store.find(n) { store.remove(pos); } }
        keep
    });
    if !added.is_empty() { store.extend_from_slice(&added); }
}
