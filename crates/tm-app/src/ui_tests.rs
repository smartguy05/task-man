//! UI tests: drive the real pages with synthetic data. They need a display, so they skip
//! (rather than fail) where GTK can't initialise. GTK may only be used from the thread that
//! initialised it, so every scenario lives in this single test.
use crate::{details::DetailsPage, processes::ProcessesPage};
use tm_core::process::{ProcessSample, RawProcess};

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

fn proc(pid: u32, name: &str, cgroup: &str, uid: u32, cpu: f64) -> ProcessSample {
    ProcessSample {
        raw: RawProcess { pid, ppid: 1, name: name.into(), state: 'S', cgroup: cgroup.into(), cmdline: name.into(),
            threads: 1, rss_kib: 1000, start_time: pid as u64, uid, ..Default::default() },
        cpu_percent: cpu,
        ..Default::default()
    }
}

fn names(p: &ProcessesPage) -> Vec<String> {
    p.rows().into_iter().map(|(_, n)| n).collect()
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn pages_build_the_right_tree() {
    if adw::init().is_err() { eprintln!("no display; skipping UI test"); return; }
    let u = uid();
    let app = |id: &str| format!("/user.slice/user-{u}.slice/user@{u}.service/app.slice/{id}");
    let session = format!("/user.slice/user-{u}.slice/user@{u}.service/session.slice/gvfs-daemon.service");

    // ---------- Processes: sections, groups, merging ----------
    let p = ProcessesPage::new(8_000_000, 4);
    // Two different app ids that resolve to the same application must share one group.
    p.seed_app("ida", "Same App");
    p.seed_app("idb", "Same App");
    p.seed_app("solo", "Lonely App");
    let mut samples = vec![
        proc(10, "same-a", &app("app-gnome-ida-1.scope"), u, 5.0),
        proc(11, "same-b", &app("app-idb-2.scope"), u, 1.0),
        proc(12, "lonely-bin", &app("app-gnome-solo-3.scope"), u, 0.5),
        proc(20, "gvfsd", &session, u, 0.0),
        proc(30, "kthreadd", "/", 0, 0.0),
        proc(31, "rcu_gp", "/", 0, 0.0),
    ];
    p.update(&samples);
    // Sections keep their fixed order; within one, rows sort by name (the Windows default);
    // multi-process groups start collapsed, a lone process is shown directly under its app name.
    assert_eq!(names(&p), strs(&["Apps (2)", "Lonely App", "Same App (2)", "Background processes (1)", "gvfsd", "System processes (1)", "Kernel threads (2)"]));
    assert_eq!(p.rows().iter().map(|r| r.0).collect::<Vec<_>>(), [0, 1, 1, 0, 1, 0, 1]);

    p.expand_all();
    assert_eq!(names(&p), strs(&["Apps (2)", "Lonely App", "Same App (2)", "same-a", "same-b", "Background processes (1)", "gvfsd", "System processes (1)", "Kernel threads (2)", "kthreadd", "rcu_gp"]));

    // A process exits: the group dissolves into a plain row, the rest is untouched.
    samples.retain(|s| s.raw.pid != 11);
    p.update(&samples);
    let n = names(&p);
    assert!(!n.iter().any(|s| s.starts_with("Same App (")), "group should have dissolved: {n:?}");
    assert!(n.contains(&"Same App".to_string()) && n.contains(&"Lonely App".to_string()), "{n:?}");

    // Sorting by CPU (descending), values update in place and rows re-sort when a value moves one:
    // the lonely app overtakes the other one. (Order changes only for a real inversion.)
    p.sort_by("CPU", true);
    samples.iter_mut().find(|s| s.raw.pid == 12).unwrap().cpu_percent = 0.5;
    p.update(&samples);
    let before = names(&p);
    assert!(before.iter().position(|s| s == "Same App") < before.iter().position(|s| s == "Lonely App"), "starts below: {before:?}");
    samples.iter_mut().find(|s| s.raw.pid == 12).unwrap().cpu_percent = 50.0;
    p.update(&samples);
    let n = names(&p);
    assert!(n.iter().position(|s| s == "Lonely App") < n.iter().position(|s| s == "Same App"), "{n:?}");

    // Search keeps the section headers but only the matching processes.
    p.search("gvfs");
    assert_eq!(names(&p), strs(&["Apps (2)", "Background processes (1)", "gvfsd", "System processes (1)"]));
    p.search("");
    assert!(names(&p).contains(&"Lonely App".to_string()));

    // A brand-new process appears, an old one is gone: counts in the headers follow.
    samples.push(proc(21, "dbus-daemon", &session, u, 0.0));
    samples.retain(|s| s.raw.pid != 30 && s.raw.pid != 31);
    p.update(&samples);
    let n = names(&p);
    assert!(n.contains(&"Background processes (1)".to_string()) && n.contains(&"System processes (0)".to_string()), "{n:?}");
    assert!(n.contains(&"gvfs-daemon (2)".to_string()), "two processes in one unit form a group: {n:?}");
    assert!(!n.iter().any(|s| s.starts_with("Kernel threads")), "{n:?}");

    // ---------- Details: flat list with user names ----------
    let d = DetailsPage::new(8_000_000, 4, Default::default());
    let flat = vec![
        proc(1, "init", "/init.scope", 0, 0.0),
        proc(2, "mine", &app("app-gnome-ida-1.scope"), u, 1.0),
        proc(3, "mine2", &app("app-gnome-ida-1.scope"), u, 2.0),
    ];
    d.update(&flat);
    let rows = d.rows();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().any(|(n, user)| n == "init" && user == "root"), "{rows:?}");
    d.update(&flat[..2]);
    assert_eq!(d.rows().len(), 2, "exited process must leave the table");

    // ---------- Details: hidden columns come back hidden ----------
    let s = crate::settings::Settings { details_hidden: vec!["GPU".into(), "Nice".into(), "Name".into()], ..Default::default() };
    let d2 = DetailsPage::new(8_000_000, 4, std::rc::Rc::new(std::cell::RefCell::new(s)));
    let cols = d2.visible_columns();
    assert!(!cols.contains(&"GPU".to_string()) && !cols.contains(&"Nice".to_string()), "{cols:?}");
    assert!(cols.contains(&"CPU".to_string()), "other columns stay: {cols:?}");
    assert!(cols.contains(&"Name".to_string()), "Name can never be hidden: {cols:?}");
    assert!(DetailsPage::new(8_000_000, 4, Default::default()).visible_columns().contains(&"GPU".to_string()));
}
