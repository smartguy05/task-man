//! The privileged side of Task Manager.
//!
//! Runs as root (D-Bus activated, exits when idle). Every request is: validated →
//! authorised through polkit → re-checked against the live process → executed.
//! Authorisation is a trait so tests can exercise the whole D-Bus path; the shipped
//! binary only ever constructs [`Polkit`].
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex},
    time::{Duration, Instant},
};
use tm_core::{actions::Op, elevated::{INTERFACE, POLKIT_ACTION}, process};
use zbus::{fdo, message::Header, zvariant::Value, Connection};

/// Signals a client may request. Anything else (SIGSEGV, SIGUSR*, ...) is refused.
pub const ALLOWED_SIGNALS: [i32; 6] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGKILL, libc::SIGSTOP, libc::SIGCONT];

pub fn validate_op(op: &Op) -> Result<(), String> {
    match op {
        Op::Signal(s) if !ALLOWED_SIGNALS.contains(s) => Err(format!("signal {s} is not allowed")),
        Op::Nice(n) if !(-20..=19).contains(n) => Err(format!("nice value {n} is out of range")),
        Op::Affinity(c) if c.is_empty() || c.len() > 1024 || c.iter().any(|&c| c >= 1024) => Err("invalid CPU list".into()),
        _ => Ok(()),
    }
}

/// The target must be a real process (not init, not us) and still the one the client saw.
pub fn validate_target(root: &Path, pid: u32, start_time: u64, own_pid: u32) -> Result<(), String> {
    if pid <= 1 || pid == own_pid { return Err("refusing to act on this process".into()); }
    match process::read_start_time(root, pid) {
        Some(t) if t == start_time => Ok(()),
        Some(_) => Err("the process changed since it was listed (pid reused)".into()),
        None => Err("no such process".into()),
    }
}

pub type AuthFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// Decides whether the D-Bus caller `sender` may use the helper.
pub trait Authorizer: Send + Sync + 'static {
    fn authorize<'a>(&'a self, conn: &'a Connection, sender: &'a str) -> AuthFuture<'a>;
}

/// The real thing: ask polkit, allowing an interactive authentication dialog.
pub struct Polkit;

impl Authorizer for Polkit {
    fn authorize<'a>(&'a self, conn: &'a Connection, sender: &'a str) -> AuthFuture<'a> {
        Box::pin(async move {
            let authority = zbus::Proxy::new(conn, "org.freedesktop.PolicyKit1", "/org/freedesktop/PolicyKit1/Authority", "org.freedesktop.PolicyKit1.Authority")
                .await.map_err(|e| format!("polkit unavailable: {e}"))?;
            // Subject = the calling D-Bus connection; polkit resolves its pid/uid/session.
            let subject = ("system-bus-name", HashMap::from([("name", Value::from(sender))]));
            let details: HashMap<&str, &str> = HashMap::new();
            const ALLOW_USER_INTERACTION: u32 = 1;
            let (authorized, _challenge, _): (bool, bool, HashMap<String, String>) = authority
                .call("CheckAuthorization", &(subject, POLKIT_ACTION, details, ALLOW_USER_INTERACTION, ""))
                .await.map_err(|e| format!("polkit check failed: {e}"))?;
            if authorized { Ok(()) } else { Err("authentication was refused or cancelled".into()) }
        })
    }
}

/// Tracks when the helper was last busy, so the binary can exit when idle.
///
/// A request in flight counts as busy for as long as it lasts: waiting for the user to type a
/// password can take minutes, and exiting then would make polkit abort the authentication.
pub struct Activity {
    last: Mutex<Instant>,
    in_flight: AtomicUsize,
}

impl Activity {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { last: Mutex::new(Instant::now()), in_flight: AtomicUsize::new(0) })
    }

    /// Mark a request as started; it counts as in flight until the returned guard drops.
    pub fn begin(self: &Arc<Self>) -> InFlight {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        InFlight(self.clone())
    }

    /// True once nothing is in flight and nothing has happened for `idle`.
    pub fn should_exit(&self, idle: Duration) -> bool {
        self.in_flight.load(Ordering::SeqCst) == 0 && self.last.lock().unwrap().elapsed() > idle
    }
}

pub struct InFlight(Arc<Activity>);

impl Drop for InFlight {
    fn drop(&mut self) {
        *self.0.last.lock().unwrap() = Instant::now();
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct Helper {
    auth: Arc<dyn Authorizer>,
    pub activity: Arc<Activity>,
    proc_root: PathBuf,
}

impl Helper {
    pub fn new(auth: Arc<dyn Authorizer>) -> Self {
        Self { auth, activity: Activity::new(), proc_root: PathBuf::from("/proc") }
    }

    async fn run(&self, hdr: &Header<'_>, conn: &Connection, pid: u32, start_time: u64, op: Op) -> fdo::Result<()> {
        let _busy = self.activity.begin();
        let own = std::process::id();
        // Cheap checks first, so junk never triggers a password prompt.
        validate_op(&op).map_err(fdo::Error::InvalidArgs)?;
        validate_target(&self.proc_root, pid, start_time, own).map_err(fdo::Error::InvalidArgs)?;
        let sender = hdr.sender().ok_or_else(|| fdo::Error::AccessDenied("no sender".into()))?;
        self.auth.authorize(conn, sender.as_str()).await.map_err(fdo::Error::AccessDenied)?;
        // The user may have spent a while at the password dialog: re-verify before acting.
        validate_target(&self.proc_root, pid, start_time, own).map_err(fdo::Error::InvalidArgs)?;
        op.apply(pid).map_err(|e| fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }
}

#[zbus::interface(name = "io.github.smartguy05.TaskMan.Helper1")]
impl Helper {
    async fn signal(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &Connection, pid: u32, start_time: u64, sig: i32) -> fdo::Result<()> {
        self.run(&hdr, conn, pid, start_time, Op::Signal(sig)).await
    }
    async fn set_nice(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &Connection, pid: u32, start_time: u64, nice: i32) -> fdo::Result<()> {
        self.run(&hdr, conn, pid, start_time, Op::Nice(nice)).await
    }
    async fn set_affinity(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &Connection, pid: u32, start_time: u64, cpus: Vec<u32>) -> fdo::Result<()> {
        self.run(&hdr, conn, pid, start_time, Op::Affinity(cpus.into_iter().map(|c| c as usize).collect())).await
    }
    async fn set_efficiency(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &Connection, pid: u32, start_time: u64, on: bool) -> fdo::Result<()> {
        self.run(&hdr, conn, pid, start_time, Op::Efficiency(on)).await
    }
}

/// The wire interface name, re-exported so tests and the binary agree with the client.
pub const WIRE_INTERFACE: &str = INTERFACE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_in_flight_keeps_the_helper_alive() {
        let a = Activity::new();
        std::thread::sleep(Duration::from_millis(30));
        assert!(a.should_exit(Duration::from_millis(10)), "idle and nothing in flight: may exit");
        let busy = a.begin();
        std::thread::sleep(Duration::from_millis(30));
        assert!(!a.should_exit(Duration::from_millis(10)), "must not exit while a request waits (e.g. for a password)");
        drop(busy);
        assert!(!a.should_exit(Duration::from_millis(10)), "just finished: the idle clock restarts");
        std::thread::sleep(Duration::from_millis(30));
        assert!(a.should_exit(Duration::from_millis(10)));
    }

    #[test]
    fn op_validation() {
        assert!(validate_op(&Op::Signal(libc::SIGTERM)).is_ok());
        assert!(validate_op(&Op::Signal(libc::SIGSEGV)).is_err());
        assert!(validate_op(&Op::Signal(0)).is_err());
        assert!(validate_op(&Op::Nice(-20)).is_ok() && validate_op(&Op::Nice(19)).is_ok());
        assert!(validate_op(&Op::Nice(20)).is_err() && validate_op(&Op::Nice(-21)).is_err());
        assert!(validate_op(&Op::Affinity(vec![0, 5])).is_ok());
        assert!(validate_op(&Op::Affinity(vec![])).is_err());
        assert!(validate_op(&Op::Affinity(vec![1024])).is_err());
        assert!(validate_op(&Op::Efficiency(true)).is_ok());
    }

    #[test]
    fn target_validation() {
        let root = Path::new("/proc");
        let me = std::process::id();
        let start = process::read_start_time(root, me).unwrap();
        assert!(validate_target(root, me, start, 999_999).is_ok());
        assert!(validate_target(root, me, start + 1, 999_999).unwrap_err().contains("changed"));
        assert!(validate_target(root, me, start, me).is_err(), "must not act on itself");
        assert!(validate_target(root, 1, 1, 999_999).is_err(), "must not act on init");
        assert!(validate_target(root, 0, 1, 999_999).is_err());
        assert!(validate_target(root, u32::MAX - 1, 1, 999_999).unwrap_err().contains("no such process"));
    }
}
