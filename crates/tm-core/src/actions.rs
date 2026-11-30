//! Things you can *do* to a process: signal, re-prioritise, pin to CPUs.
use std::io;

fn check(ret: i32) -> io::Result<()> {
    if ret == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub fn signal(pid: u32, sig: i32) -> io::Result<()> {
    // SAFETY: kill(2) takes plain integers; errors are reported via errno.
    check(unsafe { libc::kill(pid as i32, sig) })
}

pub fn end_task(pid: u32) -> io::Result<()> { signal(pid, libc::SIGTERM) }
pub fn force_kill(pid: u32) -> io::Result<()> { signal(pid, libc::SIGKILL) }
pub fn suspend(pid: u32) -> io::Result<()> { signal(pid, libc::SIGSTOP) }
pub fn resume(pid: u32) -> io::Result<()> { signal(pid, libc::SIGCONT) }

/// `root` and all its descendants (breadth-first), from `(pid, ppid)` pairs.
pub fn tree_pids(procs: &[(u32, u32)], root: u32) -> Vec<u32> {
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let parent = out[i];
        let kids: Vec<u32> = procs.iter().filter(|(pid, ppid)| *ppid == parent && !out.contains(pid)).map(|(pid, _)| *pid).collect();
        out.extend(kids);
        i += 1;
    }
    out
}

/// Set the nice value (-20..=19). Raising priority (negative) needs privileges.
pub fn set_nice(pid: u32, nice: i32) -> io::Result<()> {
    // SAFETY: plain integer arguments; the `which` constant's type differs per libc target.
    check(unsafe { libc::setpriority(libc::PRIO_PROCESS as _, pid as libc::id_t, nice) })
}

pub fn get_affinity(pid: u32) -> io::Result<Vec<usize>> {
    // SAFETY: `set` is a zeroed, correctly sized cpu_set_t owned by this frame.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        check(libc::sched_getaffinity(pid as i32, std::mem::size_of::<libc::cpu_set_t>(), &mut set))?;
        Ok((0..libc::CPU_SETSIZE as usize).filter(|&c| libc::CPU_ISSET(c, &set)).collect())
    }
}

pub fn set_affinity(pid: u32, cpus: &[usize]) -> io::Result<()> {
    if cpus.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "at least one CPU must be selected"));
    }
    // SAFETY: as above; CPU_SET only writes within the set for indexes < CPU_SETSIZE.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for &c in cpus.iter().filter(|&&c| c < libc::CPU_SETSIZE as usize) { libc::CPU_SET(c, &mut set); }
        check(libc::sched_setaffinity(pid as i32, std::mem::size_of::<libc::cpu_set_t>(), &set))
    }
}

const IOPRIO_WHO_PROCESS: i64 = 1;
const IOPRIO_CLASS_BE: i64 = 2;
const IOPRIO_CLASS_IDLE: i64 = 3;
const IOPRIO_CLASS_SHIFT: i64 = 13;

fn ioprio_set(pid: u32, class: i64, data: i64) -> io::Result<()> {
    // SAFETY: raw syscall with plain integer arguments; failure is reported via errno.
    let r = unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, pid as i64, (class << IOPRIO_CLASS_SHIFT) | data) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The I/O scheduling class of a process (0 none, 1 realtime, 2 best-effort, 3 idle).
pub fn get_ioprio_class(pid: u32) -> io::Result<i64> {
    // SAFETY: as above.
    let r = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, pid as i64) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r >> IOPRIO_CLASS_SHIFT) }
}

/// "Efficiency mode": the closest Linux equivalent is lowest CPU priority (nice 19)
/// plus idle-class I/O. Turning it off raises priority again, which needs privileges
/// for an unprivileged user (the helper can do that).
pub fn set_efficiency(pid: u32, on: bool) -> io::Result<()> {
    if on {
        ioprio_set(pid, IOPRIO_CLASS_IDLE, 0)?;
        set_nice(pid, 19)
    } else {
        set_nice(pid, 0)?;
        ioprio_set(pid, IOPRIO_CLASS_BE, 4)
    }
}

/// An operation on a process. The same operations are executed directly, or by the
/// privileged helper when we lack permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Signal(i32),
    Nice(i32),
    Affinity(Vec<usize>),
    Efficiency(bool),
}

impl Op {
    pub fn apply(&self, pid: u32) -> io::Result<()> {
        match self {
            Op::Signal(s) => signal(pid, *s),
            Op::Nice(n) => set_nice(pid, *n),
            Op::Affinity(c) => set_affinity(pid, c),
            Op::Efficiency(on) => set_efficiency(pid, *on),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command};

    /// A throwaway child that is always reaped.
    struct Sleeper(Child);
    impl Sleeper {
        fn new() -> Self { Self(Command::new("sleep").arg("30").spawn().expect("spawn sleep")) }
        fn pid(&self) -> u32 { self.0.id() }
        fn state(&self) -> char {
            let t = std::fs::read_to_string(format!("/proc/{}/stat", self.pid())).unwrap();
            t[t.rfind(')').unwrap() + 2..].chars().next().unwrap()
        }
    }
    impl Drop for Sleeper { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }

    #[test]
    fn tree_walk() {
        let procs = [(2, 1), (3, 2), (4, 2), (5, 3), (9, 8)];
        assert_eq!(tree_pids(&procs, 2), vec![2, 3, 4, 5]);
        assert_eq!(tree_pids(&procs, 5), vec![5]);
        assert_eq!(tree_pids(&procs, 77), vec![77]);
        // a cycle must not hang
        assert_eq!(tree_pids(&[(1, 2), (2, 1)], 1), vec![1, 2]);
    }

    #[test]
    fn nice_roundtrip() {
        let s = Sleeper::new();
        set_nice(s.pid(), 7).unwrap();
        let t = std::fs::read_to_string(format!("/proc/{}/stat", s.pid())).unwrap();
        let nice: i64 = t[t.rfind(')').unwrap() + 2..].split_whitespace().nth(16).unwrap().parse().unwrap();
        assert_eq!(nice, 7);
    }

    #[test]
    fn raising_priority_without_privilege_fails_cleanly() {
        let s = Sleeper::new();
        // Only meaningful for non-root; root can always do this.
        if unsafe { libc::geteuid() } != 0 {
            assert!(set_nice(s.pid(), -10).is_err());
        }
    }

    #[test]
    fn stop_and_continue() {
        let s = Sleeper::new();
        suspend(s.pid()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(s.state(), 'T');
        resume(s.pid()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_ne!(s.state(), 'T');
    }

    #[test]
    fn affinity_roundtrip() {
        let s = Sleeper::new();
        let all = get_affinity(s.pid()).unwrap();
        assert!(!all.is_empty());
        set_affinity(s.pid(), &all[..1]).unwrap();
        assert_eq!(get_affinity(s.pid()).unwrap(), vec![all[0]]);
        assert!(set_affinity(s.pid(), &[]).is_err());
    }

    #[test]
    fn efficiency_mode_lowers_cpu_and_io_priority() {
        let s = Sleeper::new();
        Op::Efficiency(true).apply(s.pid()).unwrap();
        let t = std::fs::read_to_string(format!("/proc/{}/stat", s.pid())).unwrap();
        let nice: i64 = t[t.rfind(')').unwrap() + 2..].split_whitespace().nth(16).unwrap().parse().unwrap();
        assert_eq!(nice, 19);
        assert_eq!(get_ioprio_class(s.pid()).unwrap(), IOPRIO_CLASS_IDLE);
        // Turning it off needs privilege to lower nice: it must fail cleanly, not panic.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(Op::Efficiency(false).apply(s.pid()).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn op_dispatch() {
        let s = Sleeper::new();
        Op::Nice(3).apply(s.pid()).unwrap();
        Op::Signal(libc::SIGSTOP).apply(s.pid()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(s.state(), 'T');
        Op::Signal(libc::SIGCONT).apply(s.pid()).unwrap();
        assert!(Op::Affinity(vec![]).apply(s.pid()).is_err());
        assert!(Op::Signal(libc::SIGTERM).apply(u32::MAX - 1).is_err()); // nonexistent pid
    }

    #[test]
    fn end_task_terminates() {
        let mut s = Sleeper::new();
        end_task(s.pid()).unwrap();
        let status = s.0.wait().unwrap();
        assert!(!status.success());
    }
}
