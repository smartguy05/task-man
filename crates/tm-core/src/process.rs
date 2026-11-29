//! Process table sampling from `/proc/[pid]/{stat,status,io,cmdline,cgroup}`.
use std::{collections::HashMap, fs, io::Read, path::{Path, PathBuf}, sync::Arc};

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

/// Fields that never change for a given (pid, start_time); read once.
#[derive(Clone)]
struct Static {
    start_time: u64,
    uid: u32,
    cmdline: Arc<str>,
    cgroup: Arc<str>,
    /// `/proc/<pid>/io` is only readable for our own processes; don't retry the others every tick.
    io_readable: bool,
}

/// Scans a /proc-shaped root. Per tick it reads only `stat` (+ `io` when
/// permitted); uid/cmdline/cgroup are cached per (pid, start_time).
#[derive(Default)]
pub struct ProcessScanner {
    cache: HashMap<u32, Static>,
    buf: String,
    path: PathBuf,
}

/// Read a whole (small) file into `buf`, reusing its allocation.
fn read_into(path: &Path, buf: &mut String) -> bool {
    buf.clear();
    fs::File::open(path).and_then(|mut f| f.read_to_string(buf)).is_ok()
}

impl ProcessScanner {
    pub fn scan(&mut self, root: &Path) -> Vec<RawProcess> {
        let Ok(rd) = fs::read_dir(root) else { return vec![] };
        let mut seen = std::collections::HashSet::with_capacity(self.cache.len());
        let mut out = Vec::with_capacity(self.cache.len());
        for pid in rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()) {
            self.path.clear();
            self.path.push(root);
            self.path.push(pid.to_string());
            self.path.push("stat");
            if !read_into(&self.path, &mut self.buf) { continue; }
            let Some(mut p) = parse_stat(pid, &self.buf) else { continue };
            let fresh = !matches!(self.cache.get(&pid), Some(c) if c.start_time == p.start_time);
            if fresh {
                let dir = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
                let uid = fs::read_to_string(dir.join("status")).map(|s| parse_status(&s).0).unwrap_or(0);
                let cmdline = fs::read(dir.join("cmdline")).map(|b| parse_cmdline(&String::from_utf8_lossy(&b))).unwrap_or_default();
                let cgroup = fs::read_to_string(dir.join("cgroup")).map(|s| parse_cgroup(&s)).unwrap_or_default();
                self.cache.insert(pid, Static { start_time: p.start_time, uid, cmdline: cmdline.into(), cgroup: cgroup.into(), io_readable: true });
            }
            let c = self.cache.get_mut(&pid).expect("just inserted or present");
            (p.uid, p.cmdline, p.cgroup) = (c.uid, c.cmdline.clone(), c.cgroup.clone());
            if c.io_readable {
                self.path.pop();
                self.path.push("io");
                if read_into(&self.path, &mut self.buf) {
                    (p.read_bytes, p.write_bytes) = parse_io(&self.buf);
                } else {
                    c.io_readable = false;
                }
            }
            seen.insert(pid);
            out.push(p);
        }
        self.cache.retain(|pid, _| seen.contains(pid));
        out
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

/// Stateful sampler: call `sample` once per tick with the current
/// total-CPU jiffies (from `/proc/stat`) and the elapsed seconds.
#[derive(Default)]
pub struct ProcessSampler {
    prev: HashMap<u32, RawProcess>,
    prev_total: u64,
}

impl ProcessSampler {
    pub fn sample(&mut self, procs: Vec<RawProcess>, total_jiffies: u64, dt_secs: f64) -> Vec<ProcessSample> {
        let dtotal = total_jiffies.saturating_sub(self.prev_total);
        let out = procs
            .iter()
            .map(|p| {
                let old = self.prev.get(&p.pid);
                let (cpu, r, w) = match old {
                    Some(o) if dtotal > 0 && dt_secs > 0.0 => (
                        p.cpu_ticks.saturating_sub(o.cpu_ticks) as f64 * 100.0 / dtotal as f64,
                        p.read_bytes.saturating_sub(o.read_bytes) as f64 / dt_secs,
                        p.write_bytes.saturating_sub(o.write_bytes) as f64 / dt_secs,
                    ),
                    _ => (0.0, 0.0, 0.0),
                };
                ProcessSample { raw: p.clone(), cpu_percent: cpu, read_bps: r, write_bps: w, ..Default::default() }
            })
            .collect();
        self.prev = procs.into_iter().map(|p| (p.pid, p)).collect();
        self.prev_total = total_jiffies;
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
    fn live_proc_contains_self() {
        let all = read_all(Path::new("/proc"));
        let me = std::process::id();
        let p = all.iter().find(|p| p.pid == me).expect("self in /proc");
        assert!(p.rss_kib > 0 && !p.name.is_empty());
    }
}
