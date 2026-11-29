mod details;
mod fmt;
mod graph;
mod perf;
mod processes;
mod services;
mod startup;
mod table;

use adw::prelude::*;
use gtk::glib;
use std::{cell::RefCell, rc::Rc, time::Duration};
use tm_core::{process::ProcessSample, sampler::{StaticInfo, SystemSampler, Tick}};

const APP_ID: &str = "io.github.smartguy05.TaskMan";

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| load_css());
    app.connect_activate(build_ui);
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

fn build_ui(app: &adw::Application) {
    let stack = gtk::Stack::builder().hexpand(true).vexpand(true).build();
    let info = StaticInfo::gather();
    let perf = perf::build(&info);
    let procs_page = Rc::new(processes::ProcessesPage::new(info.mem_total_kib));
    stack.add_named(&procs_page.widget, Some("Processes"));
    stack.add_named(&perf.widget, Some("Performance"));
    let details_page = Rc::new(details::DetailsPage::new(info.mem_total_kib, info.cpu.logical));
    stack.add_named(&details_page.widget, Some("Details"));
    stack.add_named(&services::build(), Some("Services"));
    stack.add_named(&startup::build(), Some("Startup apps"));

    let nav = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
    nav.add_css_class("nav-rail");
    for (icon, title) in [
        ("view-list-symbolic", "Processes"),
        ("utilities-system-monitor-symbolic", "Performance"),
        ("view-continuous-symbolic", "Details"),
        ("emblem-system-symbolic", "Services"),
        ("system-run-symbolic", "Startup apps"),
    ] {
        nav.append(&nav_row(icon, title));
    }
    {
        let stack = stack.clone();
        nav.connect_row_selected(move |_, row| {
            if let Some(r) = row { stack.set_visible_child_name(r.widget_name().as_str()); }
        });
    }
    // `--tab <name>` opens a specific tab (default: Performance).
    let wanted = std::env::args().skip_while(|a| a != "--tab").nth(1).map(|t| t.to_lowercase());
    let start = (0..5).find(|&i| {
        nav.row_at_index(i).is_some_and(|r| wanted.as_deref().is_some_and(|w| r.widget_name().to_lowercase().starts_with(w)))
    }).unwrap_or(1);
    nav.select_row(nav.row_at_index(start).as_ref());

    let split = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    split.append(&nav);
    split.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    split.append(&stack);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Task Manager", "")).build());
    toolbar.set_content(Some(&split));

    adw::ApplicationWindow::builder()
        .application(app).title("Task Manager").content(&toolbar)
        .default_width(1100).default_height(720).build()
        .present();

    // Sampling runs on a worker thread so the UI never blocks on /proc I/O.
    let (tx, rx) = async_channel::bounded::<Tick>(1);
    std::thread::spawn(move || {
        let mut sampler = SystemSampler::new(&info);
        loop {
            std::thread::sleep(Duration::from_secs(1));
            // Receiver gone => window closed; stop sampling.
            if tx.send_blocking(sampler.tick()).is_err() { break; }
        }
    });
    // The process tables are only refreshed while visible (re-sorting ~700 rows a
    // second for a hidden table is wasted work); showing one catches up at once.
    let last: Rc<RefCell<Vec<ProcessSample>>> = Rc::default();
    {
        let (p, l) = (procs_page.clone(), last.clone());
        procs_page.widget.connect_map(move |_| p.update(&l.borrow()));
        let (d, l) = (details_page.clone(), last.clone());
        details_page.widget.connect_map(move |_| d.update(&l.borrow()));
    }
    glib::spawn_future_local(async move {
        while let Ok(mut tick) = rx.recv().await {
            perf.update(&tick);
            *last.borrow_mut() = std::mem::take(&mut tick.processes);
            let samples = last.borrow();
            if procs_page.widget.is_mapped() { procs_page.update(&samples); }
            if details_page.widget.is_mapped() { details_page.update(&samples); }
        }
    });
}
