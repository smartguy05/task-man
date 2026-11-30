mod details;
mod fmt;
mod graph;
mod perf;
mod prefs;
mod procops;
mod processes;
mod services;
mod settings;
mod startup;
mod table;
#[cfg(test)]
mod ui_tests;

use adw::prelude::*;
use gtk::glib;
use settings::{Settings, TABS};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc},
    time::{Duration, Instant},
};
use tm_core::{process::ProcessSample, sampler::{StaticInfo, SystemSampler, Tick}};

const APP_ID: &str = "io.github.smartguy05.TaskMan";

fn main() -> glib::ExitCode {
    // This UI is text tables and small graphs, where GTK's software (Cairo) renderer costs
    // the same CPU as the GPU renderers but ~45 MB less memory (no GPU driver mappings).
    // An explicit GSK_RENDERER from the user wins.
    if std::env::var_os("GSK_RENDERER").is_none() {
        // SAFETY: first statement of main; no other thread exists yet to race with the environment.
        unsafe { std::env::set_var("GSK_RENDERER", "cairo") };
    }
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| load_css());
    app.connect_activate(|app| {
        // Already running (e.g. the shortcut was pressed again): just bring it forward.
        if let Some(w) = app.active_window() { w.present(); return; }
        build_ui(app);
    });
    // We parse our own options (`--tab`); GApplication would reject them.
    app.run_with_args(&[std::env::args().next().unwrap_or_default()])
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("../../../data/style.css"));
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().expect("display"),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn nav_row(icon: &str, title: &str) -> gtk::ListBoxRow {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.append(&gtk::Image::from_icon_name(icon));
    b.append(&gtk::Label::new(Some(title)));
    gtk::ListBoxRow::builder().child(&b).name(title).build()
}

/// Shared with the sampler thread.
struct Control {
    /// Refresh period of the process lists in ms (0 = paused).
    interval_ms: Arc<AtomicU64>,
    /// True while a process list is on screen.
    need_processes: Arc<AtomicBool>,
    /// True while the Performance tab is on screen (GPU, drive temperatures etc. are only read then).
    need_details: Arc<AtomicBool>,
    /// Ask for an immediate full sample (a tab that needs fresh data just appeared).
    force_scan: Arc<AtomicBool>,
}

/// Sampling runs on its own thread so the UI never blocks on /proc I/O.
/// Sends `(tick, graph)`: `graph` is true about once a second; extra ticks (fast refresh
/// or a forced scan) only carry process data, so the graphs keep a steady time axis.
fn spawn_sampler(info: StaticInfo, c: &Control) -> async_channel::Receiver<(Tick, bool)> {
    let (tx, rx) = async_channel::bounded(1);
    let (interval, need, force, details) = (c.interval_ms.clone(), c.need_processes.clone(), c.force_scan.clone(), c.need_details.clone());
    std::thread::spawn(move || {
        let mut sampler = SystemSampler::new(&info);
        let (mut last_tick, mut last_graph, mut last_scan) = (Instant::now(), Instant::now(), Instant::now() - Duration::from_secs(3600));
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let rate = interval.load(Ordering::Relaxed);
            let period = if rate > 0 && rate <= 500 { 500 } else { 1000 };
            let forced = force.swap(false, Ordering::Relaxed);
            let now = Instant::now();
            if !forced && now.duration_since(last_tick) < Duration::from_millis(period - 50) { continue; }
            last_tick = now;
            let graph = !forced && now.duration_since(last_graph) >= Duration::from_millis(950);
            if graph { last_graph = now; }
            let due = rate > 0 && now.duration_since(last_scan) + Duration::from_millis(100) >= Duration::from_millis(rate);
            let want = need.load(Ordering::Relaxed) && due || forced;
            if want { last_scan = now; }
            // Receiver gone => window closed; stop sampling.
            let want_details = details.load(Ordering::Relaxed) || forced;
            if tx.send_blocking((sampler.tick(want, want_details), graph)).is_err() { break; }
        }
    });
    rx
}

fn build_ui(app: &adw::Application) {
    let settings = Rc::new(RefCell::new(Settings::load()));
    let info = StaticInfo::gather();
    let ctl = Control {
        interval_ms: Arc::new(AtomicU64::new(settings.borrow().refresh.millis())),
        need_processes: Arc::default(),
        need_details: Arc::new(AtomicBool::new(true)), // the first tick may be on the Performance tab
        force_scan: Arc::default(),
    };

    let stack = gtk::Stack::builder().hexpand(true).vexpand(true).build();
    let perf = Rc::new(RefCell::new(perf::build(&info)));
    stack.add_named(&perf.borrow().widget, Some("Performance"));
    let force_on_map = { let f = ctl.force_scan.clone(); move |w: &gtk::Widget| { let f = f.clone(); w.connect_map(move |_| f.store(true, Ordering::Relaxed)); } };
    force_on_map(&perf.borrow().widget);

    // Pages other than Performance are built the first time they are shown: each one (tables,
    // models, menus) costs memory and start-up time, and you only ever look at one at a time.
    // Performance stays eager so its graphs have history from the start.
    let last: Rc<RefCell<Vec<ProcessSample>>> = Rc::default();
    let procs_cell: Rc<RefCell<Option<Rc<processes::ProcessesPage>>>> = Rc::default();
    let details_cell: Rc<RefCell<Option<Rc<details::DetailsPage>>>> = Rc::default();
    let ensure_page: Rc<dyn Fn(&str)> = {
        let (stack, settings, force, interval) = (stack.clone(), settings.clone(), ctl.force_scan.clone(), ctl.interval_ms.clone());
        let (procs_cell, details_cell, last) = (procs_cell.clone(), details_cell.clone(), last.clone());
        let (mem_total, cpus) = (info.mem_total_kib, info.cpu.logical);
        Rc::new(move |name: &str| {
            if stack.child_by_name(name).is_some() { return; }
            match name {
                "Processes" => {
                    let page = Rc::new(processes::ProcessesPage::new(mem_total, cpus));
                    stack.add_named(&page.widget, Some("Processes"));
                    let (force, p, l) = (force.clone(), page.clone(), last.clone());
                    // Showing a list scans at once and catches up with the latest data.
                    page.widget.connect_map(move |_| { force.store(true, Ordering::Relaxed); p.update(&l.borrow()); });
                    *procs_cell.borrow_mut() = Some(page);
                }
                "Details" => {
                    let page = Rc::new(details::DetailsPage::new(mem_total, cpus, settings.clone()));
                    stack.add_named(&page.widget, Some("Details"));
                    let (force, d, l) = (force.clone(), page.clone(), last.clone());
                    page.widget.connect_map(move |_| { force.store(true, Ordering::Relaxed); d.update(&l.borrow()); });
                    *details_cell.borrow_mut() = Some(page);
                }
                "Services" => { stack.add_named(&services::build(), Some("Services")); }
                "Startup apps" => { stack.add_named(&startup::build(), Some("Startup apps")); }
                "Settings" => { stack.add_named(&prefs::build(settings.clone(), interval.clone()), Some("Settings")); }
                _ => {}
            }
        })
    };

    // Navigation rail: the tabs on top, Settings pinned at the bottom (like Windows).
    let nav = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).vexpand(true).build();
    nav.add_css_class("nav-rail");
    for (icon, title) in [
        ("view-list-symbolic", TABS[0]),
        ("utilities-system-monitor-symbolic", TABS[1]),
        ("view-continuous-symbolic", TABS[2]),
        ("emblem-system-symbolic", TABS[3]),
        ("system-run-symbolic", TABS[4]),
    ] { nav.append(&nav_row(icon, title)); }
    let bottom = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
    bottom.add_css_class("nav-rail");
    bottom.append(&nav_row("preferences-system-symbolic", "Settings"));
    for (this, other) in [(&nav, &bottom), (&bottom, &nav)] {
        let (stack, other, ensure) = (stack.clone(), other.clone(), ensure_page.clone());
        this.connect_row_selected(move |_, row| {
            if let Some(r) = row {
                ensure(r.widget_name().as_str());
                stack.set_visible_child_name(r.widget_name().as_str());
                other.unselect_all();
            }
        });
    }
    let rail = gtk::Box::new(gtk::Orientation::Vertical, 0);
    rail.append(&nav);
    rail.append(&bottom);

    // `--tab <name>` overrides the default tab from Settings.
    let wanted = std::env::args().skip_while(|a| a != "--tab").nth(1);
    let start = wanted.as_deref().and_then(settings::tab_index)
        .or_else(|| settings::tab_index(&settings.borrow().default_tab)).unwrap_or(1);
    let start_on_settings = wanted.as_deref().is_some_and(|w| !w.is_empty() && "settings".starts_with(&w.to_lowercase()));
    if start_on_settings {
        bottom.select_row(bottom.row_at_index(0).as_ref());
    } else {
        nav.select_row(nav.row_at_index(start as i32).as_ref());
    }

    let split = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    split.append(&rail);
    split.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    split.append(&stack);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new("Task Manager", "")).build());
    toolbar.set_content(Some(&split));

    let (w, h) = { let s = settings.borrow(); (s.width, s.height) };
    let window = adw::ApplicationWindow::builder().application(app).title("Task Manager").content(&toolbar)
        .default_width(w).default_height(h).build();
    {
        let settings = settings.clone();
        window.connect_close_request(move |win| {
            if !win.is_maximized() && !win.is_fullscreen() {
                let mut s = settings.borrow_mut();
                (s.width, s.height) = (win.width(), win.height());
                if let Err(e) = s.save() { eprintln!("task-man: couldn't save settings: {e}"); }
            }
            glib::Propagation::Proceed
        });
    }
    // With nothing selected in the top list, GTK would select its first row when the window
    // takes focus and override Settings; focus the Settings row instead.
    if start_on_settings { GtkWindowExt::set_focus(&window, bottom.row_at_index(0).as_ref()); }
    // Regaining focus: refresh the process lists at once so they never look stale.
    {
        let force = ctl.force_scan.clone();
        window.connect_is_active_notify(move |w| if w.is_active() { force.store(true, Ordering::Relaxed); });
    }
    window.present();

    // Process lists refresh only while visible (re-sorting ~700 rows for a hidden table
    // is wasted work); each page scans at once when shown (see `ensure_page`).
    let rx = spawn_sampler(info, &ctl);
    let (need, need_details) = (ctl.need_processes.clone(), ctl.need_details.clone());
    let (settings_ui, window) = (settings.clone(), window.clone());
    glib::spawn_future_local(async move {
        while let Ok((mut tick, graph)) = rx.recv().await {
            // A disk or network interface appeared/disappeared: rebuild the Performance page.
            if let Some(new_info) = tick.new_info.take() {
                let shown = stack.visible_child_name();
                let fresh = perf::build(&new_info);
                let old = perf.replace(fresh);
                stack.remove(&old.widget);
                stack.add_named(&perf.borrow().widget, Some("Performance"));
                force_on_map(&perf.borrow().widget);
                if let Some(n) = shown { stack.set_visible_child_name(&n); }
            }
            if graph { perf.borrow().update(&tick); }
            if !tick.processes.is_empty() {
                *last.borrow_mut() = std::mem::take(&mut tick.processes);
                let samples = last.borrow();
                if let Some(p) = procs_cell.borrow().as_ref().filter(|p| p.widget.is_mapped()) { p.update(&samples); }
                if let Some(d) = details_cell.borrow().as_ref().filter(|d| d.widget.is_mapped()) { d.update(&samples); }
            }
            // A list is only worth refreshing while someone can be looking at it.
            let watching = !settings_ui.borrow().pause_in_background || window.is_active();
            let showing_list = procs_cell.borrow().as_ref().is_some_and(|p| p.widget.is_mapped())
                || details_cell.borrow().as_ref().is_some_and(|d| d.widget.is_mapped());
            need.store(showing_list && watching, Ordering::Relaxed);
            need_details.store(perf.borrow().widget.is_mapped(), Ordering::Relaxed);
        }
    });
}
