//! Settings page.
use crate::settings::{RefreshRate, Settings, TABS};
use adw::prelude::*;
use std::{cell::RefCell, path::Path, rc::Rc, sync::{atomic::{AtomicU64, Ordering}, Arc}};

const HELPER_SERVICE: &str = "/usr/share/dbus-1/system-services/io.github.smartguy05.TaskMan.Helper.service";

fn combo(title: &str, subtitle: &str, items: &[&str], selected: u32) -> adw::ComboRow {
    let row = adw::ComboRow::builder().title(title).subtitle(subtitle).model(&gtk::StringList::new(items)).build();
    row.set_selected(selected);
    row
}

pub fn build(settings: Rc<RefCell<Settings>>, interval: Arc<AtomicU64>) -> gtk::Widget {
    let page = adw::PreferencesPage::new();

    let speed = adw::PreferencesGroup::builder().title("Update speed")
        .description("How often the Processes and Details lists refresh. Graphs always update every second.").build();
    let labels: Vec<&str> = RefreshRate::ALL.iter().map(|r| r.label()).collect();
    let row = combo("Process lists", "Choose Paused to freeze them while you look", &labels, settings.borrow().refresh.index());
    {
        let settings = settings.clone();
        row.connect_selected_notify(move |r| {
            let rate = RefreshRate::ALL[(r.selected() as usize).min(RefreshRate::ALL.len() - 1)];
            interval.store(rate.millis(), Ordering::Relaxed);
            settings.borrow_mut().refresh = rate;
            save(&settings);
        });
    }
    speed.add(&row);
    let bg = adw::SwitchRow::builder().title("Pause lists in the background")
        .subtitle("Stop refreshing the process lists while this window isn't focused, and catch up when it is")
        .active(settings.borrow().pause_in_background).build();
    {
        let settings = settings.clone();
        bg.connect_active_notify(move |r| {
            settings.borrow_mut().pause_in_background = r.is_active();
            save(&settings);
        });
    }
    speed.add(&bg);
    page.add(&speed);

    let general = adw::PreferencesGroup::builder().title("General").build();
    let cur = TABS.iter().position(|t| *t == settings.borrow().default_tab).unwrap_or(1) as u32;
    let tab_row = combo("Open on", "The tab shown when Task Manager starts", &TABS, cur);
    {
        let settings = settings.clone();
        tab_row.connect_selected_notify(move |r| {
            settings.borrow_mut().default_tab = TABS[(r.selected() as usize).min(TABS.len() - 1)].to_string();
            save(&settings);
        });
    }
    general.add(&tab_row);
    page.add(&general);

    let about = adw::PreferencesGroup::builder().title("About").build();
    let helper_installed = Path::new(HELPER_SERVICE).exists();
    let helper = adw::ActionRow::builder().title("Administrator helper")
        .subtitle(if helper_installed { "Installed — you'll be asked for your password when an action needs it" }
                  else { "Not installed — actions on other users' processes will fail (see the README)" }).build();
    about.add(&helper);
    about.add(&adw::ActionRow::builder().title("Version").subtitle(env!("CARGO_PKG_VERSION")).build());
    page.add(&about);
    page.upcast()
}

fn save(s: &Rc<RefCell<Settings>>) {
    if let Err(e) = s.borrow().save() { eprintln!("task-man: couldn't save settings: {e}"); }
}
