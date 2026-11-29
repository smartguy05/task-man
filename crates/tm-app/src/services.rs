//! Services tab: systemd units (system or user manager) with start/stop/restart.
//! D-Bus calls run on a worker thread; the UI only ever sees finished results.
use crate::table::*;
use adw::prelude::*;
use gtk::{gio, glib};
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, rc::Rc, sync::mpsc};
use tm_core::services::{Action, Bus, Systemd, Unit};

enum Cmd {
    Refresh(Bus),
    Act(Bus, String, Action),
}

enum Msg {
    Units(Bus, Result<Vec<Unit>, String>),
    Done(Result<(), String>),
}

fn spawn_worker(rx: mpsc::Receiver<Cmd>, tx: async_channel::Sender<Msg>) {
    std::thread::spawn(move || {
        let (mut system, mut session): (Option<Systemd>, Option<Systemd>) = (None, None);
        for cmd in rx {
            let bus = match &cmd { Cmd::Refresh(b) | Cmd::Act(b, ..) => *b };
            let slot = if bus == Bus::System { &mut system } else { &mut session };
            if slot.is_none() {
                match Systemd::connect(bus) {
                    Ok(s) => *slot = Some(s),
                    Err(e) => {
                        let m = format!("Couldn't connect to systemd: {e}");
                        let _ = tx.send_blocking(match cmd { Cmd::Refresh(b) => Msg::Units(b, Err(m)), _ => Msg::Done(Err(m)) });
                        continue;
                    }
                }
            }
            let sd = slot.as_ref().expect("connected");
            let msg = match cmd {
                Cmd::Refresh(b) => Msg::Units(b, sd.list_services().map_err(|e| e.to_string())),
                Cmd::Act(_, name, a) => Msg::Done(sd.act(&name, a).map_err(|e| e.to_string())),
            };
            if tx.send_blocking(msg).is_err() { break; }
        }
    });
}

fn bus_label(i: u32) -> Bus {
    if i == 0 { Bus::System } else { Bus::Session }
}

pub fn build() -> gtk::Widget {
    let store = gio::ListStore::new::<Node>();
    let index: Rc<RefCell<HashMap<String, Node>>> = Rc::default();

    let search = gtk::SearchEntry::builder().placeholder_text("Search services").hexpand(true).build();
    let sc = search.clone();
    let filter = gtk::CustomFilter::new(move |o| {
        let q = sc.text().to_lowercase();
        q.is_empty() || { let r = node_of(o).row(); r.name.to_lowercase().contains(&q) || r.desc.to_lowercase().contains(&q) }
    });
    let f = filter.clone();
    search.connect_search_changed(move |_| f.changed(gtk::FilterChange::Different));
    let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter));

    let view = gtk::ColumnView::builder().show_row_separators(false).build();
    view.add_css_class("proc-view");
    let col = |title, width, numeric, text: Box<dyn Fn(&Row) -> String>, cmp: Box<dyn Fn(&Row, &Row) -> std::cmp::Ordering>| {
        Col { title, width, numeric, tree: false, text, heat: Box::new(|_| None), cmp }
    };
    let descending = sort_direction(&view);
    for c in [
        col("Name", 260, false, Box::new(|r| r.name.clone()), Box::new(|a, b| cmp_ci(&a.name, &b.name))),
        col("PID", 80, true, Box::new(|r| if r.pid == 0 { String::new() } else { r.pid.to_string() }), Box::new(|a, b| a.pid.cmp(&b.pid))),
        col("Status", 100, false, Box::new(|r| r.status.clone()), Box::new(|a, b| a.status.cmp(&b.status))),
        col("Startup", 100, false, Box::new(|r| r.startup.clone()), Box::new(|a, b| a.startup.cmp(&b.startup))),
        col("Description", 0, false, Box::new(|r| r.desc.clone()), Box::new(|a, b| cmp_ci(&a.desc, &b.desc))),
    ] { add_column(&view, c, descending.clone()); }
    let sorter = view.sorter();
    let selection = gtk::SingleSelection::new(Some(gtk::SortListModel::new(Some(filtered), sorter.clone())));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);
    view.set_model(Some(&selection));
    if let Some(c) = view.columns().item(0).and_downcast::<gtk::ColumnViewColumn>() {
        view.sort_by_column(Some(&c), gtk::SortType::Ascending);
    }

    // ----- toolbar -----
    let scope = gtk::DropDown::from_strings(&["System services", "User services"]);
    let (start, stop, restart) = (gtk::Button::with_label("Start"), gtk::Button::with_label("Stop"), gtk::Button::with_label("Restart"));
    for b in [&start, &stop, &restart] { b.set_sensitive(false); }
    let title = gtk::Label::new(Some("Services"));
    title.add_css_class("page-title");
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_margin_top(12); bar.set_margin_bottom(8); bar.set_margin_start(16); bar.set_margin_end(16);
    for w in [title.upcast_ref::<gtk::Widget>(), scope.upcast_ref(), search.upcast_ref(), start.upcast_ref(), stop.upcast_ref(), restart.upcast_ref()] { bar.append(w); }
    let status = gtk::Label::builder().halign(gtk::Align::Start).margin_start(16).margin_bottom(6).build();
    status.add_css_class("dim");
    status.set_visible(false);

    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.append(&bar);
    page.append(&status);
    page.append(&gtk::ScrolledWindow::builder().child(&view).vexpand(true).build());

    // ----- worker plumbing -----
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (msg_tx, msg_rx) = async_channel::unbounded::<Msg>();
    spawn_worker(cmd_rx, msg_tx);
    let inflight = Rc::new(Cell::new(false));
    let bus = Rc::new(Cell::new(Bus::System));

    let refresh: Rc<dyn Fn()> = {
        let (tx, bus, inflight) = (cmd_tx.clone(), bus.clone(), inflight.clone());
        Rc::new(move || { if !inflight.replace(true) { let _ = tx.send(Cmd::Refresh(bus.get())); } })
    };

    let selected = { let s = selection.clone(); move || s.selected_item().and_downcast::<Node>() };
    let sync_buttons = {
        let (start, stop, restart, sel) = (start.clone(), stop.clone(), restart.clone(), selected.clone());
        Rc::new(move || {
            let n = sel();
            let active = n.as_ref().is_some_and(|n| n.row().active);
            start.set_sensitive(n.is_some() && !active);
            stop.set_sensitive(active);
            restart.set_sensitive(n.is_some());
        })
    };
    selection.connect_selection_changed({ let s = sync_buttons.clone(); move |_, _, _| s() });

    for (btn, action) in [(&start, Action::Start), (&stop, Action::Stop), (&restart, Action::Restart)] {
        let (tx, bus, sel) = (cmd_tx.clone(), bus.clone(), selected.clone());
        btn.connect_clicked(move |_| {
            if let Some(n) = sel() { let _ = tx.send(Cmd::Act(bus.get(), n.row().id.clone(), action)); }
        });
    }
    scope.connect_selected_notify({
        let (bus, refresh, inflight, store, index) = (bus.clone(), refresh.clone(), inflight.clone(), store.clone(), index.clone());
        move |d| {
            bus.set(bus_label(d.selected()));
            store.remove_all();
            index.borrow_mut().clear();
            inflight.set(false); // a stale in-flight reply for the old bus is discarded below
            refresh();
        }
    });

    // ----- results -----
    {
        let (store, index, bus, inflight, refresh, sync, page, status) =
            (store.clone(), index.clone(), bus.clone(), inflight.clone(), refresh.clone(), sync_buttons.clone(), page.clone(), status.clone());
        glib::spawn_future_local(async move {
            while let Ok(msg) = msg_rx.recv().await {
                match msg {
                    Msg::Units(b, res) => {
                        inflight.set(false);
                        if b != bus.get() { refresh(); continue; } // reply for a bus we've left
                        match res {
                            Ok(units) => {
                                status.set_visible(false);
                                reconcile(&store, &mut index.borrow_mut(), units);
                                sorter.as_ref().inspect(|s| s.changed(gtk::SorterChange::Different));
                                sync();
                            }
                            Err(e) => { status.set_text(&e); status.set_visible(true); }
                        }
                    }
                    Msg::Done(res) => {
                        if let Err(e) = res {
                            let dlg = adw::AlertDialog::new(Some("Couldn't change service"), Some(&e));
                            dlg.add_response("ok", "OK");
                            dlg.present(Some(&page));
                        }
                        refresh();
                    }
                }
            }
        });
    }

    page.connect_map({ let r = refresh.clone(); move |_| r() });
    glib::timeout_add_seconds_local(5, { let (p, r) = (page.clone(), refresh); move || { if p.is_mapped() { r(); } glib::ControlFlow::Continue } });
    page.upcast()
}

fn reconcile(store: &gio::ListStore, index: &mut HashMap<String, Node>, units: Vec<Unit>) {
    let mut added = Vec::new();
    let mut alive = HashSet::with_capacity(units.len());
    for u in units {
        alive.insert(u.name.clone());
        let upd = |r: &mut Row| {
            r.name = u.name.trim_end_matches(".service").to_string();
            r.desc = u.description.clone();
            r.pid = u.main_pid;
            r.status = u.status().to_string();
            r.startup = u.startup.clone();
            r.active = u.is_running();
        };
        match index.get(&u.name) {
            Some(n) => { n.update(upd); }
            None => {
                let n = Node::new(Row { kind: Kind::Leaf, id: u.name.clone(), ..Default::default() });
                n.update(upd);
                index.insert(u.name.clone(), n.clone());
                added.push(n);
            }
        }
    }
    index.retain(|name, n| {
        let keep = alive.contains(name);
        if !keep { if let Some(pos) = store.find(n) { store.remove(pos); } }
        keep
    });
    if !added.is_empty() { store.extend_from_slice(&added); }
}
