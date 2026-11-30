//! Process table sampling from `/proc/[pid]/{stat,status,io,cmdline,cgroup}`.
use std::{collections::HashMap, fs, os::unix::fs::FileExt, path::{Path, PathBuf}, sync::{Arc, Once}};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawProcess {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub state: char,
    /// utime + stime, in clock ticks (cumulative).
    pub cpu_ticks: u64,
    /// Process start time in clock ticks since boot (with pid, a unique identity).
    pub start_time: u64,
    pub nice: i64,
    pub threads: u32,
    pub rss_kib: u64,
    pub uid: u32,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub cmdline: Arc<str>,
    pub cgroup: Arc<str>,
    /// True when the scanner did not re-read this process this tick and is repeating its last
    /// reading (kernel threads, which almost never change). Rates must then be held, not recomputed.
    pub replayed: bool,
}

/// A process's start time (clock ticks since boot): with the pid, its identity. `None` if it is gone.
pub fn read_start_time(root: &Path, pid: u32) -> Option<u64> {
    parse_stat(pid, &fs::read_to_string(root.join(pid.to_string()).join("stat")).ok()?).map(|p| p.start_time)
}

/// Number of processes, without reading any of them.
pub fn count_pids(root: &Path) -> usize {
    fs::read_dir(root).map(|rd| rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()).count()).unwrap_or(0)
}

/// Kernel scheduling entities (threads) from `/proc/loadavg`'s `running/total` field.
pub fn thread_total() -> Option<u64> {
    parse_loadavg_threads(&fs::read_to_string("/proc/loadavg").ok()?)
}

pub fn parse_loadavg_threads(text: &str) -> Option<u64> {
    text.split_whitespace().nth(3)?.split_once('/')?.1.parse().ok()
}

/// Clock ticks per second (the unit of `cpu_ticks`).
pub fn clk_tck() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 { t as u64 } else { 100 }
}

fn page_kib() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if p > 0 { p as u64 / 1024 } else { 4 }
}

/// Parse `/proc/[pid]/stat`. The comm field may contain spaces and parens,
/// so split on the *last* ')'.
pub fn parse_stat(pid: u32, text: &str) -> Option<RawProcess> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let name = text[open + 1..close].to_string();
    // Fields after the command name: [0]=state, [1]=ppid, [11]=utime, [12]=stime,
    // [16]=nice, [17]=num_threads, [19]=starttime, [21]=rss (pages). Fixed array: no allocation.
    let mut rest = [""; 22];
    let mut count = 0;
    for (slot, tok) in rest.iter_mut().zip(text[close + 1..].split_whitespace()) { *slot = tok; count += 1; }
    if count < rest.len() { return None; }
    let n = |i: usize| rest[i].parse::<i64>().ok();
    Some(RawProcess {
        pid,
        ppid: n(1)? as u32,
        name,
        state: rest[0].chars().next()?,
        cpu_ticks: (n(11)? + n(12)?) as u64,
        nice: n(16)?,
        threads: n(17)? as u32,
        start_time: n(19)? as u64,
        rss_kib: (n(21)?.max(0) as u64) * page_kib(),
        ..Default::default()
    })
}

/// Parse `/proc/[pid]/status` for (uid, VmRSS KiB). Kernel threads have no VmRSS.
pub fn parse_status(text: &str) -> (u32, u64) {
    let (mut uid, mut rss) = (0, 0);
    for l in text.lines() {
        if let Some(v) = l.strip_prefix("Uid:") {
            uid = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
        } else if let Some(v) = l.strip_prefix("VmRSS:") {
            rss = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
        }
    }
    (uid, rss)
}

/// Parse `/proc/[pid]/io` for (read_bytes, write_bytes).
pub fn parse_io(text: &str) -> (u64, u64) {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    (get("read_bytes:"), get("write_bytes:"))
}

pub fn parse_cmdline(raw: &str) -> String {
    raw.trim_end_matches('\0').replace('\0', " ")
}

/// cgroup v2 line is `0::/path`. Returns the path.
pub fn parse_cgroup(text: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix("0::"))
        .unwrap_or("")
        .to_string()
}

/// Per-process state kept between scans: the fields that never change for a given
/// (pid, start_time), plus open handles so each tick is one `pread` instead of open+read+close.
struct Static {
    start_time: u64,
    uid: u32,
    cmdline: Arc<str>,
    cgroup: Arc<str>,
    /// `/proc/<pid>/stat`, kept open. `pread` at offset 0 regenerates the file each time.
    stat: fs::File,
    /// `/proc/<pid>/io` — only openable for our own processes; `None` = never retry.
    io: Option<fs::File>,
    /// Kernel thread (parent is kthreadd): read only every `KTHREAD_EVERY` scans.
    kthread: bool,
    last_raw: Option<RawProcess>,
}

/// Scans a /proc-shaped root. Per tick it re-reads only `stat` (+ `io` when permitted) through
/// cached open file handles; uid/cmdline/cgroup are cached per (pid, start_time).
/// Kernel threads (over half of all processes on a typical desktop) are re-read this often.
const KTHREAD_EVERY: u64 = 5;

pub struct ProcessScanner {
    cache: HashMap<u32, Static>,
    buf: Vec<u8>,
    path: PathBuf,
    scans: u64,
}

impl Default for ProcessScanner {
    fn default() -> Self {
        raise_nofile_limit();
        Self { cache: HashMap::new(), buf: vec![0; 8192], path: PathBuf::new(), scans: 0 }
    }
}

/// Holding a file open per process needs more than the usual soft limit of 1024 on a busy box.
fn raise_nofile_limit() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain getrlimit/setrlimit on a local struct; failure just keeps the old limit.
        unsafe {
            let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 && l.rlim_cur < l.rlim_max {
                l.rlim_cur = l.rlim_max.min(65536);
                libc::setrlimit(libc::RLIMIT_NOFILE, &l);
            }
        }
    });
}

/// Re-read a small /proc file from the start through an already-open handle.
fn pread_text<'a>(f: &fs::File, buf: &'a mut [u8]) -> Option<std::borrow::Cow<'a, str>> {
    let n = f.read_at(buf, 0).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]))
}

impl ProcessScanner {
    pub fn scan(&mut self, root: &Path) -> Vec<RawProcess> {
        let Ok(rd) = fs::read_dir(root) else { return vec![] };
        let mut seen = std::collections::HashSet::with_capacity(self.cache.len());
        let mut out = Vec::with_capacity(self.cache.len());
        self.scans += 1;
        for pid in rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()) {
            // Kernel threads: repeat the last reading on most scans (staggered by pid).
            if let Some(c) = self.cache.get(&pid)
                && c.kthread && !(self.scans + pid as u64).is_multiple_of(KTHREAD_EVERY)
                    && let Some(last) = &c.last_raw {
                        let mut p = last.clone();
                        p.replayed = true;
                        seen.insert(pid);
                        out.push(p);
                        continue;
                    }
            // Fast path: a cached handle. If the process was replaced or the read fails, start over.
            let fast = self.cache.get(&pid).and_then(|c| {
                let p = parse_stat(pid, &pread_text(&c.stat, &mut self.buf)?)?;
                (p.start_time == c.start_time).then_some(p)
            });
            let mut p = match fast {
                Some(p) => p,
                None => match self.open_fresh(root, pid) { Some(p) => p, None => continue },
            };
            let c = self.cache.get_mut(&pid).expect("present after open_fresh or fast path");
            (p.uid, p.cmdline, p.cgroup) = (c.uid, c.cmdline.clone(), c.cgroup.clone());
            if let Some(f) = &c.io {
                match pread_text(f, &mut self.buf) {
                    Some(t) => (p.read_bytes, p.write_bytes) = parse_io(&t),
                    None => c.io = None,
                }
            }
            if c.kthread { c.last_raw = Some(p.clone()); }
            seen.insert(pid);
            out.push(p);
        }
        self.cache.retain(|pid, _| seen.contains(pid));
        out
    }

    /// First sight of a process (or a changed one): open its files and read the static fields.
    fn open_fresh(&mut self, root: &Path, pid: u32) -> Option<RawProcess> {
        self.path.clear();
        self.path.push(root);
        self.path.push(pid.to_string());
        let dir = self.path.clone();
        let stat = fs::File::open(dir.join("stat")).ok()?;
        let p = parse_stat(pid, &pread_text(&stat, &mut self.buf)?)?;
        let uid = fs::read_to_string(dir.join("status")).map(|s| parse_status(&s).0).unwrap_or(0);
        let cmdline = fs::read(dir.join("cmdline")).map(|b| parse_cmdline(&String::from_utf8_lossy(&b))).unwrap_or_default();
        let cgroup = fs::read_to_string(dir.join("cgroup")).map(|s| parse_cgroup(&s)).unwrap_or_default();
        let io = fs::File::open(dir.join("io")).ok();
        let kthread = p.ppid == 2 || pid == 2;
        self.cache.insert(pid, Static { start_time: p.start_time, uid, cmdline: cmdline.into(), cgroup: cgroup.into(), stat, io, kthread, last_raw: None });
        Some(p)
    }
}

/// One-shot scan (no caching across calls).
pub fn read_all(root: &Path) -> Vec<RawProcess> {
    ProcessScanner::default().scan(root)
}

/// A process with rates computed against the previous sample.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProcessSample {
    pub raw: RawProcess,
    /// Busiest GPU engine's share of time (0..=100), own processes only.
    pub gpu_percent: f64,
    pub gpu_vram_kib: u64,
    /// Share of *total* machine CPU (0..=100), like Task Manager.
    pub cpu_percent: f64,
    pub read_bps: f64,
    pub write_bps: f64,
}

/// What a process looked like when its rates were last computed.
struct Base {
    start_time: u64,
    cpu_ticks: u64,
    read_bytes: u64,
    write_bytes: u64,
    /// Total-CPU jiffies and the sampler's clock at that moment.
    total: u64,
    clock: f64,
    /// The rates computed then, held while the process isn't re-read (`replayed`).
    rates: (f64, f64, f64),
}

/// Stateful sampler: call `sample` once per tick with the current total-CPU jiffies
/// (from `/proc/stat`) and the seconds since the previous call. Each process keeps its own
/// baseline, so processes read less often (kernel threads) get correct averages over their
/// own window and hold their value in between, instead of dropping to 0.
#[derive(Default)]
pub struct ProcessSampler {
    prev: HashMap<u32, Base>,
    clock: f64,
}

impl ProcessSampler {
    pub fn sample(&mut self, procs: Vec<RawProcess>, total_jiffies: u64, dt_secs: f64) -> Vec<ProcessSample> {
        self.clock += dt_secs.max(0.0);
        let clock = self.clock;
        let mut seen = std::collections::HashSet::with_capacity(procs.len());
        let out = procs
            .into_iter()
            .map(|p| {
                seen.insert(p.pid);
                let rates = match self.prev.get_mut(&p.pid) {
                    Some(b) if b.start_time == p.start_time && p.replayed => b.rates,
                    Some(b) if b.start_time == p.start_time => {
                        let (dtotal, dt) = (total_jiffies.saturating_sub(b.total), clock - b.clock);
                        let rates = if dtotal > 0 && dt > 0.0 {
                            (
                                p.cpu_ticks.saturating_sub(b.cpu_ticks) as f64 * 100.0 / dtotal as f64,
                                p.read_bytes.saturating_sub(b.read_bytes) as f64 / dt,
                                p.write_bytes.saturating_sub(b.write_bytes) as f64 / dt,
                            )
                        } else {
                            b.rates
                        };
                        *b = Base { start_time: p.start_time, cpu_ticks: p.cpu_ticks, read_bytes: p.read_bytes, write_bytes: p.write_bytes, total: total_jiffies, clock, rates };
                        rates
                    }
                    // First sighting (or a recycled pid): no baseline yet, so no rate.
                    _ => {
                        self.prev.insert(p.pid, Base { start_time: p.start_time, cpu_ticks: p.cpu_ticks, read_bytes: p.read_bytes, write_bytes: p.write_bytes, total: total_jiffies, clock, rates: (0.0, 0.0, 0.0) });
                        (0.0, 0.0, 0.0)
                    }
                };
                ProcessSample { raw: p, cpu_percent: rates.0, read_bps: rates.1, write_bps: rates.2, ..Default::default() }
            })
            .collect();
        self.prev.retain(|pid, _| seen.contains(pid));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "1234 (my (weird) app) S 1 1234 1234 0 -1 4194560 100 0 0 0 70 30 0 0 20 5 8 0 12345 1000000 500 18446744073709551615";

    #[test]
    fn stat_handles_parens_in_comm() {
        let p = parse_stat(1234, STAT).unwrap();
        assert_eq!(p.name, "my (weird) app");
        assert_eq!(p.state, 'S');
        assert_eq!(p.ppid, 1);
        assert_eq!(p.cpu_ticks, 100);
        assert_eq!(p.nice, 5);
        assert_eq!(p.threads, 8);
    }

    #[test]
    fn status_and_io_and_misc() {
        assert_eq!(parse_status("Name:\tx\nUid:\t1000\t1000\t1000\t1000\nVmRSS:\t  2048 kB\n"), (1000, 2048));
        assert_eq!(parse_status("Uid:\t0\t0\t0\t0\n"), (0, 0));
        assert_eq!(parse_io("rchar: 5\nread_bytes: 4096\nwrite_bytes: 8192\n"), (4096, 8192));
        assert_eq!(parse_cmdline("a\0b\0c\0"), "a b c");
        assert_eq!(parse_cgroup("0::/user.slice/app-foo.scope\n"), "/user.slice/app-foo.scope");
    }

    #[test]
    fn replayed_processes_hold_their_rate_and_average_over_their_own_window() {
        let mk = |ticks, replayed| RawProcess { pid: 7, start_time: 1, cpu_ticks: ticks, replayed, ..Default::default() };
        let mut s = ProcessSampler::default();
        s.sample(vec![mk(0, false)], 1000, 1.0); // baseline at total=1000
        // four ticks where the scanner just repeats its old reading: the rate must not collapse to 0
        let mut last = 0.0;
        for i in 1..=4 {
            let held = s.sample(vec![mk(0, true)], 1000 + 100 * i, 1.0);
            assert_eq!(held[0].cpu_percent, 0.0); // still the first rate (0), held
            last = held[0].cpu_percent;
        }
        assert_eq!(last, 0.0);
        // the real re-read: 50 ticks over the 500 jiffies since *its own* baseline = 10 %
        let fresh = s.sample(vec![mk(50, false)], 1500, 1.0);
        assert!((fresh[0].cpu_percent - 10.0).abs() < 1e-9, "{}", fresh[0].cpu_percent);
        // and then it is held at that value while replayed
        let held = s.sample(vec![mk(50, true)], 1600, 1.0);
        assert!((held[0].cpu_percent - 10.0).abs() < 1e-9);
    }

    #[test]
    fn a_recycled_pid_does_not_inherit_the_old_baseline() {
        let mk = |start, ticks| RawProcess { pid: 9, start_time: start, cpu_ticks: ticks, ..Default::default() };
        let mut s = ProcessSampler::default();
        s.sample(vec![mk(1, 1_000_000)], 1000, 1.0);
        let r = s.sample(vec![mk(2, 5)], 1100, 1.0); // same pid, different process
        assert_eq!(r[0].cpu_percent, 0.0);
    }

    #[test]
    fn kernel_threads_are_replayed_between_reads() {
        let Some(kt) = std::fs::read_dir("/proc").unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .find(|&p| read_process_ppid(p) == Some(2)) else { return }; // no kernel threads visible: skip
        let mut sc = ProcessScanner::default();
        let (mut fresh, mut replayed) = (0, 0);
        for _ in 0..10 {
            if let Some(p) = sc.scan(Path::new("/proc")).into_iter().find(|p| p.pid == kt) {
                if p.replayed { replayed += 1 } else { fresh += 1 }
            }
        }
        assert!(fresh >= 2 && replayed >= 6, "fresh={fresh} replayed={replayed}: expected ~1 in {KTHREAD_EVERY} to be re-read");
    }

    fn read_process_ppid(pid: u32) -> Option<u32> {
        parse_stat(pid, &fs::read_to_string(format!("/proc/{pid}/stat")).ok()?).map(|p| p.ppid)
    }

    #[test]
    fn sampler_computes_rates() {
        let mk = |ticks, rb| RawProcess { pid: 1, cpu_ticks: ticks, read_bytes: rb, ..Default::default() };
        let mut s = ProcessSampler::default();
        let first = s.sample(vec![mk(100, 0)], 1000, 1.0);
        assert_eq!(first[0].cpu_percent, 0.0); // no baseline yet
        let second = s.sample(vec![mk(150, 2000)], 1200, 2.0);
        assert!((second[0].cpu_percent - 25.0).abs() < 1e-9); // 50 of 200 jiffies
        assert!((second[0].read_bps - 1000.0).abs() < 1e-9);
    }

    #[test]
    fn stat_yields_start_time_and_rss() {
        let p = parse_stat(1234, STAT).unwrap();
        assert_eq!(p.start_time, 12345);
        assert_eq!(p.rss_kib, 500 * page_kib());
    }

    #[test]
    fn scanner_caches_static_fields_and_drops_exited() {
        let mut sc = ProcessScanner::default();
        let first = sc.scan(Path::new("/proc"));
        let me = std::process::id();
        let a = first.iter().find(|p| p.pid == me).unwrap();
        assert!(!a.cmdline.is_empty());
        let second = sc.scan(Path::new("/proc"));
        assert_eq!(second.iter().find(|p| p.pid == me).unwrap().cmdline, a.cmdline);
        assert!(sc.cache.contains_key(&me));
    }

    #[test]
    fn cheap_counters() {
        assert_eq!(parse_loadavg_threads("0.10 0.20 0.30 2/1234 5678\n"), Some(1234));
        assert_eq!(parse_loadavg_threads("garbage"), None);
        assert!(count_pids(Path::new("/proc")) > 0 && thread_total().unwrap() > 0);
        let me = std::process::id();
        assert!(read_start_time(Path::new("/proc"), me).is_some());
        assert_eq!(read_start_time(Path::new("/proc"), u32::MAX - 1), None);
    }

    #[test]
    fn clock_ticks_are_positive() {
        assert!(clk_tck() >= 1);
    }

    #[test]
    fn cached_handles_give_the_same_answers_as_a_fresh_scan() {
        let mut sc = ProcessScanner::default();
        let first = sc.scan(Path::new("/proc"));
        let me = std::process::id();
        assert!(sc.cache.get(&me).is_some_and(|c| c.stat.metadata().is_ok()), "handle kept open");
        // burn a little CPU so the cumulative tick counter can only grow
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_millis(60) { std::hint::black_box(1 + 1); }
        let second = sc.scan(Path::new("/proc"));
        let (a, b) = (first.iter().find(|p| p.pid == me).unwrap(), second.iter().find(|p| p.pid == me).unwrap());
        assert_eq!((&a.name, a.start_time, &a.cmdline, &a.cgroup, a.uid), (&b.name, b.start_time, &b.cmdline, &b.cgroup, b.uid));
        assert!(b.cpu_ticks >= a.cpu_ticks, "fast path must read fresh values, not a stale snapshot");
        // a brand new scanner (all slow paths) agrees on the identity fields
        let fresh = ProcessScanner::default().scan(Path::new("/proc"));
        assert_eq!(fresh.iter().find(|p| p.pid == me).unwrap().start_time, b.start_time);
    }

    #[test]
    fn a_process_that_exits_is_dropped_and_its_handle_closed() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let mut sc = ProcessScanner::default();
        assert!(sc.scan(Path::new("/proc")).iter().any(|p| p.pid == pid));
        assert!(sc.cache.contains_key(&pid));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!sc.scan(Path::new("/proc")).iter().any(|p| p.pid == pid));
        assert!(!sc.cache.contains_key(&pid), "handle for the dead process must be released");
    }

    #[test]
    fn live_proc_contains_self() {
        let all = read_all(Path::new("/proc"));
        let me = std::process::id();
        let p = all.iter().find(|p| p.pid == me).expect("self in /proc");
        assert!(p.rss_kib > 0 && !p.name.is_empty());
    }
}
