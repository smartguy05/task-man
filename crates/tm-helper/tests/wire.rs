//! End-to-end over a real D-Bus (the session bus): client -> helper -> process.
//! Uses stand-in authorisers; the production binary only ever uses polkit.
use std::{process::{Child, Command}, sync::Arc, time::Duration};
use tm_core::{actions::Op, elevated::{Elevated, ElevatedError, OBJECT_PATH}, process};
use tm_helper::{AuthFuture, Authorizer, Helper};
use zbus::{blocking::Connection as Blocking, Connection};

struct AllowAll;
struct DenyAll;
impl Authorizer for AllowAll { fn authorize<'a>(&'a self, _: &'a Connection, _: &'a str) -> AuthFuture<'a> { Box::pin(async { Ok(()) }) } }
impl Authorizer for DenyAll { fn authorize<'a>(&'a self, _: &'a Connection, _: &'a str) -> AuthFuture<'a> { Box::pin(async { Err("denied".into()) }) } }

struct Sleeper(Child);
impl Sleeper {
    fn new() -> Self { Self(Command::new("sleep").arg("30").spawn().unwrap()) }
    fn pid(&self) -> u32 { self.0.id() }
    fn start(&self) -> u64 { process::read_start_time(std::path::Path::new("/proc"), self.pid()).unwrap() }
    fn stat_field(&self, i: usize) -> String {
        let t = std::fs::read_to_string(format!("/proc/{}/stat", self.pid())).unwrap();
        t[t.rfind(')').unwrap() + 2..].split_whitespace().nth(i).unwrap().to_string()
    }
}
impl Drop for Sleeper { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }

/// Serve a helper on the session bus under a unique name; `None` if there is no session bus.
fn serve(tag: &str, auth: Arc<dyn Authorizer>) -> Option<(Blocking, Elevated)> {
    let name = format!("io.github.smartguy05.TaskMan.HelperTest{tag}{}", std::process::id());
    let server = zbus::blocking::connection::Builder::session().ok()?.name(name.as_str()).ok()?
        .serve_at(OBJECT_PATH, Helper::new(auth)).ok()?.build().ok()?;
    let client = Elevated::connect(Blocking::session(), &name).ok()?;
    Some((server, client))
}

#[test]
fn operations_work_over_the_wire() {
    let Some((_srv, h)) = serve("ok", Arc::new(AllowAll)) else { eprintln!("no session bus; skipping"); return };
    let s = Sleeper::new();

    h.apply(s.pid(), s.start(), &Op::Nice(4)).unwrap();
    assert_eq!(s.stat_field(16), "4");

    h.apply(s.pid(), s.start(), &Op::Signal(libc::SIGSTOP)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(s.stat_field(0), "T");
    h.apply(s.pid(), s.start(), &Op::Signal(libc::SIGCONT)).unwrap();

    h.apply(s.pid(), s.start(), &Op::Affinity(vec![0])).unwrap();
    assert_eq!(tm_core::actions::get_affinity(s.pid()).unwrap(), vec![0]);

    h.apply(s.pid(), s.start(), &Op::Efficiency(true)).unwrap();
    assert_eq!(s.stat_field(16), "19");

    h.apply(s.pid(), s.start(), &Op::Signal(libc::SIGTERM)).unwrap();
}

#[test]
fn bad_requests_are_refused_before_any_action() {
    let Some((_srv, h)) = serve("bad", Arc::new(AllowAll)) else { return };
    let s = Sleeper::new();
    let failed = |r: Result<(), ElevatedError>| matches!(r, Err(ElevatedError::Failed(_)));
    assert!(failed(h.apply(s.pid(), s.start(), &Op::Signal(libc::SIGSEGV))), "disallowed signal");
    assert!(failed(h.apply(s.pid(), s.start(), &Op::Nice(-50))), "nice out of range");
    assert!(failed(h.apply(s.pid(), s.start(), &Op::Affinity(vec![5000]))), "cpu out of range");
    assert!(failed(h.apply(1, 1, &Op::Signal(libc::SIGTERM))), "init is protected");
    // a recycled/changed pid: wrong start time must not be acted on
    let e = h.apply(s.pid(), s.start() + 1, &Op::Signal(libc::SIGKILL)).unwrap_err();
    assert!(e.to_string().contains("changed"), "{e}");
    assert_eq!(s.stat_field(0).chars().next(), Some('S'), "process must be untouched and still alive");
}

#[test]
fn refused_authorisation_blocks_the_action() {
    let Some((_srv, h)) = serve("deny", Arc::new(DenyAll)) else { return };
    let s = Sleeper::new();
    assert!(matches!(h.apply(s.pid(), s.start(), &Op::Signal(libc::SIGKILL)), Err(ElevatedError::Denied(_))));
    assert_ne!(s.stat_field(0), "Z", "process must survive a denied request");
    assert_eq!(s.stat_field(16), "0");
}

/// Waits like a user typing a password.
struct SlowAllow(Duration);
impl Authorizer for SlowAllow {
    fn authorize<'a>(&'a self, _: &'a Connection, _: &'a str) -> AuthFuture<'a> {
        let d = self.0;
        Box::pin(async move { std::thread::sleep(d); Ok(()) })
    }
}

#[test]
fn a_slow_authorisation_is_not_cut_short_by_the_idle_timeout() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let helper = Helper::new(Arc::new(SlowAllow(Duration::from_millis(700))));
    let activity = helper.activity.clone();
    let name = format!("io.github.smartguy05.TaskMan.HelperTestslow{}", std::process::id());
    let Ok(builder) = zbus::blocking::connection::Builder::session() else { return };
    let Ok(_srv) = builder.name(name.as_str()).and_then(|b| b.serve_at(OBJECT_PATH, helper)).and_then(|b| b.build()) else { return };
    let h = Elevated::connect(Blocking::session(), &name).unwrap();
    let s = Sleeper::new();

    // The real binary exits once `should_exit(30 s)`. Here the "idle timeout" is 150 ms and the
    // request takes 700 ms, so the old watchdog (which only looked at the request's start) would
    // have fired while the request was still waiting. Poll it for the whole duration.
    let (finished, violated) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (a, f, v) = (activity.clone(), finished.clone(), violated.clone());
    let dog = std::thread::spawn(move || {
        while !f.load(SeqCst) {
            if a.should_exit(Duration::from_millis(150)) && !f.load(SeqCst) { v.store(true, SeqCst); }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let started = std::time::Instant::now();
    let r = h.apply(s.pid(), s.start(), &Op::Nice(2));
    finished.store(true, SeqCst);
    dog.join().unwrap();
    r.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(700), "the authoriser really did take its time");
    assert_eq!(s.stat_field(16), "2", "the operation still ran after the slow authorisation");
    assert!(!violated.load(SeqCst), "the helper would have exited while a request was waiting for authorisation");
    // ...and once the request is done, the idle clock runs again as normal.
    std::thread::sleep(Duration::from_millis(200));
    assert!(activity.should_exit(Duration::from_millis(150)));
}
