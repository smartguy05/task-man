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
