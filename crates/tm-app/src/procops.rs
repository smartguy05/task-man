//! Process actions shared by the Processes and Details tabs: one set of actions,
//! one menu, and a runner that falls back to the privileged helper when needed.
use adw::prelude::*;
use gtk::{gio, glib};
use std::{cell::RefCell, rc::Rc};
use tm_core::{actions::{self, Op}, elevated, process::ProcessSample};

/// `(pid, start_time)` of what the user has selected (several for an app group).
pub type Targets = Rc<dyn Fn() -> Vec<(u32, u64)>>;

pub fn report(parent: &impl IsA<gtk::Widget>, what: &str, msg: &str) {
    let dlg = adw::AlertDialog::new(Some(what), Some(msg));
    dlg.add_response("ok", "OK");
    dlg.present(Some(parent));
}

/// Apply `op` to every target. Permission problems are retried through the polkit-gated
/// helper. Runs off the UI thread because an authentication dialog may be open for a while.
pub fn run_op(parent: &impl IsA<gtk::Widget>, what: &'static str, targets: Vec<(u32, u64)>, op: Op) {
    if targets.is_empty() { return; }
    let parent = parent.clone().upcast::<gtk::Widget>();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || {
            let mut first_err = None;
            for (pid, start) in targets {
                if let Err(e) = elevated::apply_with_fallback(pid, start, &op) {
                    first_err.get_or_insert(format!("PID {pid}: {e}"));
                }
            }
            first_err
        }).await;
        match result {
            Ok(Some(msg)) => report(&parent, what, &msg),
            Ok(None) => {}
            Err(_) => report(&parent, what, "The operation failed unexpectedly."),
        }
    });
}

fn affinity_dialog(parent: &gtk::Widget, targets: Vec<(u32, u64)>, cpu_count: usize) {
    let Some(&(first, _)) = targets.first() else { return };
    let current = match actions::get_affinity(first) {
        Ok(c) => c,
        Err(e) => return report(parent, "Couldn't read CPU affinity", &e.to_string()),
    };
    let n = cpu_count.max(current.iter().max().map_or(0, |m| m + 1));
    let grid = gtk::Grid::builder().column_spacing(14).row_spacing(6).halign(gtk::Align::Center).build();
    let boxes: Vec<gtk::CheckButton> = (0..n).map(|c| {
        let b = gtk::CheckButton::with_label(&format!("CPU {c}"));
        b.set_active(current.contains(&c));
        grid.attach(&b, (c % 4) as i32, (c / 4) as i32, 1, 1);
        b
    }).collect();
    let body = if targets.len() == 1 { format!("Which logical processors may PID {first} run on?") }
        else { format!("Which logical processors may these {} processes run on?", targets.len()) };
    let dlg = adw::AlertDialog::new(Some("Processor affinity"), Some(&body));
    dlg.set_extra_child(Some(&grid));
    dlg.add_response("cancel", "Cancel");
    dlg.add_response("apply", "Apply");
    dlg.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    let parent2 = parent.clone();
    dlg.connect_response(Some("apply"), move |_, _| {
        let chosen: Vec<usize> = boxes.iter().enumerate().filter(|(_, b)| b.is_active()).map(|(i, _)| i).collect();
        if chosen.is_empty() { return report(&parent2, "Couldn't set affinity", "Select at least one processor."); }
        run_op(&parent2, "Couldn't set affinity", targets.clone(), Op::Affinity(chosen));
    });
    dlg.present(Some(parent));
}

pub struct ProcActions {
    /// Latest `(pid, ppid, start_time)` of every process, for "End process tree".
    tree: Rc<RefCell<Vec<(u32, u32, u64)>>>,
}

impl ProcActions {
    /// Install the `proc.*` actions on `parent`.
    pub fn install(parent: &gtk::Box, selected: Targets, cpu_count: usize) -> Self {
        let tree: Rc<RefCell<Vec<(u32, u32, u64)>>> = Rc::default();
        let group = gio::SimpleActionGroup::new();
        let simple = |name: &str, what: &'static str, op: Op| {
            let a = gio::SimpleAction::new(name, None);
            let (parent, selected) = (parent.clone(), selected.clone());
            a.connect_activate(move |_, _| run_op(&parent, what, selected(), op.clone()));
            group.add_action(&a);
        };
        simple("end", "Couldn't end task", Op::Signal(libc::SIGTERM));
        simple("kill", "Couldn't force-kill", Op::Signal(libc::SIGKILL));
        simple("suspend", "Couldn't suspend", Op::Signal(libc::SIGSTOP));
        simple("resume", "Couldn't resume", Op::Signal(libc::SIGCONT));
        simple("efficiency-on", "Couldn't enable efficiency mode", Op::Efficiency(true));
        simple("efficiency-off", "Couldn't disable efficiency mode", Op::Efficiency(false));
        {
            let a = gio::SimpleAction::new("end-tree", None);
            let (parent, selected, tree) = (parent.clone(), selected.clone(), tree.clone());
            a.connect_activate(move |_, _| {
                let t = tree.borrow();
                let pairs: Vec<(u32, u32)> = t.iter().map(|&(p, pp, _)| (p, pp)).collect();
                let mut all = Vec::new();
                for (pid, _) in selected() {
                    for p in actions::tree_pids(&pairs, pid).into_iter().rev() { // children first
                        if let Some(&(_, _, st)) = t.iter().find(|x| x.0 == p) { if !all.contains(&(p, st)) { all.push((p, st)); } }
                    }
                }
                drop(t);
                run_op(&parent, "Couldn't end process tree", all, Op::Signal(libc::SIGTERM));
            });
            group.add_action(&a);
        }
        {
            let a = gio::SimpleAction::new("priority", Some(glib::VariantTy::INT32));
            let (parent, selected) = (parent.clone(), selected.clone());
            a.connect_activate(move |_, v| {
                if let Some(nice) = v.and_then(|v| v.get::<i32>()) { run_op(&parent, "Couldn't change priority", selected(), Op::Nice(nice)); }
            });
            group.add_action(&a);
        }
        {
            let a = gio::SimpleAction::new("affinity", None);
            let (parent, selected) = (parent.clone(), selected.clone());
            a.connect_activate(move |_, _| affinity_dialog(parent.upcast_ref(), selected(), cpu_count));
            group.add_action(&a);
        }
        parent.insert_action_group("proc", Some(&group));
        Self { tree }
    }

    pub fn set_tree(&self, samples: &[ProcessSample]) {
        let mut t = self.tree.borrow_mut();
        t.clear();
        t.extend(samples.iter().map(|s| (s.raw.pid, s.raw.ppid, s.raw.start_time)));
    }

    pub fn menu() -> gio::Menu {
        let prio = gio::Menu::new();
        for (label, nice) in [("High (−10)", -10), ("Above normal (−5)", -5), ("Normal (0)", 0), ("Below normal (5)", 5), ("Low (10)", 10)] {
            prio.append(Some(label), Some(&format!("proc.priority({nice})")));
        }
        let eff = gio::Menu::new();
        eff.append(Some("Turn on"), Some("proc.efficiency-on"));
        eff.append(Some("Turn off"), Some("proc.efficiency-off"));
        let menu = gio::Menu::new();
        let section = |items: &[(&str, &str)]| { let m = gio::Menu::new(); for (l, a) in items { m.append(Some(l), Some(a)); } m };
        menu.append_section(None, &section(&[("End task", "proc.end"), ("End process tree", "proc.end-tree"), ("Force kill", "proc.kill")]));
        menu.append_section(None, &section(&[("Suspend", "proc.suspend"), ("Resume", "proc.resume")]));
        let tune = gio::Menu::new();
        tune.append_submenu(Some("Efficiency mode"), &eff);
        tune.append_submenu(Some("Set priority"), &prio);
        tune.append(Some("Set affinity…"), Some("proc.affinity"));
        menu.append_section(None, &tune);
        menu
    }
}
