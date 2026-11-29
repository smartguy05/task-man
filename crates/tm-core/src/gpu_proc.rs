//! Per-process GPU usage from DRM `fdinfo` (`/proc/<pid>/fdinfo/<fd>`).
//!
//! Utilisation is the busiest *engine's* share of wall time (like Task Manager's
//! per-process GPU column); memory is dedicated VRAM. Only processes we may
//! inspect (our own) are reported. Finding which fds are DRM fds is the
//! expensive part, so it is cached per process and refreshed on a stagger.
use std::{collections::{HashMap, HashSet}, fs, path::Path};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrmClient {
    pub id: u64,
    /// Engine name -> cumulative busy nanoseconds.
    pub engines: HashMap<String, u64>,
    pub vram_kib: u64,
}

/// Parse one fdinfo file; `None` unless it belongs to a DRM client.
pub fn parse_drm_fdinfo(text: &str) -> Option<DrmClient> {
    let mut c = DrmClient::default();
    let (mut is_drm, mut has_id) = (false, false);
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        if k == "drm-driver" { is_drm = true; }
        else if k == "drm-client-id" { c.id = v.parse().ok()?; has_id = true; }
        else if let Some(e) = k.strip_prefix("drm-engine-") {
            // "drm-engine-capacity-*" is a divisor, not time.
            if !e.starts_with("capacity-") {
                c.engines.insert(e.to_string(), v.split_whitespace().next()?.parse().ok()?);
            }
        } else if k == "drm-memory-vram" || k == "drm-resident-vram" {
            let kib = v.split_whitespace().next()?.parse().ok()?;
            c.vram_kib = c.vram_kib.max(kib);
        }
    }
    (is_drm && has_id).then_some(c)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GpuUse {
    pub percent: f64,
    pub vram_kib: u64,
}

struct FdCache {
    start_time: u64,
    /// One fd per distinct DRM client. fds of the same client report identical numbers, and
    /// each read makes the driver walk the client's buffers, so reading them all is wasteful.
    reps: Vec<u32>,
    scanned_at: u64,
}

#[derive(Default)]
pub struct GpuProcScanner {
    fds: HashMap<u32, FdCache>,
    /// pid -> (engine -> total ns) at the previous tick.
    prev: HashMap<u32, HashMap<String, u64>>,
    tick: u64,
    /// Results of the last real measurement, repeated on the scans in between.
    held: HashMap<u32, GpuUse>,
    /// Seconds accumulated since the last real measurement.
    acc_dt: f64,
}

/// Re-list a running process's fds this often (new processes are listed at once); fd listing is the costly part.
const REFRESH_EVERY: u64 = 60;
/// Measure GPU use on every Nth scan (holding the value in between).
const MEASURE_EVERY: u64 = 2;

impl GpuProcScanner {
    /// The DRM fds of a process, reduced to one representative per client.
    fn client_fds(root: &Path, pid: u32) -> Vec<u32> {
        let mut fds = Self::drm_fds(root, pid);
        fds.sort_unstable();
        let mut seen = HashSet::new();
        fds.retain(|fd| {
            fs::read_to_string(root.join(format!("{pid}/fdinfo/{fd}"))).ok().and_then(|t| parse_drm_fdinfo(&t)).is_some_and(|c| seen.insert(c.id))
        });
        fds
    }

    fn drm_fds(root: &Path, pid: u32) -> Vec<u32> {
        let Ok(rd) = fs::read_dir(root.join(pid.to_string()).join("fd")) else { return vec![] };
        rd.filter_map(|e| {
            let e = e.ok()?;
            let target = fs::read_link(e.path()).ok()?;
            target.to_str()?.starts_with("/dev/dri/").then(|| e.file_name().to_str()?.parse().ok()).flatten()
        }).collect()
    }

    /// `procs` is `(pid, start_time, uid)`; `dt` is seconds since the previous call.
    pub fn scan(&mut self, root: &Path, procs: &[(u32, u64, u32)], my_uid: u32, dt: f64) -> HashMap<u32, GpuUse> {
        self.tick += 1;
        // Reading a client's fdinfo makes the driver walk its buffers (~45 µs each), so measure
        // only every other scan and hold the value; the rate then spans both scans.
        self.acc_dt += dt;
        if !(self.tick - 1).is_multiple_of(MEASURE_EVERY) {
            let alive: HashSet<u32> = procs.iter().map(|p| p.0).collect();
            self.held.retain(|pid, _| alive.contains(pid));
            return self.held.clone();
        }
        let dt = std::mem::take(&mut self.acc_dt);
        let mut out = HashMap::new();
        let mut seen = HashSet::new();
        for &(pid, start, _) in procs.iter().filter(|p| p.2 == my_uid) {
            seen.insert(pid);
            // Stagger rescans by pid so they don't all land on the same tick.
            let stale = self.fds.get(&pid).is_none_or(|c| c.start_time != start || (self.tick + pid as u64).is_multiple_of(REFRESH_EVERY) && self.tick - c.scanned_at >= REFRESH_EVERY);
            if stale {
                self.fds.insert(pid, FdCache { start_time: start, reps: Self::client_fds(root, pid), scanned_at: self.tick });
            }
            let cache = &self.fds[&pid];
            if cache.reps.is_empty() { continue; }
            // Several fds can share one client; count each client once.
            let mut clients: HashMap<u64, DrmClient> = HashMap::new();
            for fd in &cache.reps {
                if let Some(c) = fs::read_to_string(root.join(format!("{pid}/fdinfo/{fd}"))).ok().and_then(|t| parse_drm_fdinfo(&t)) {
                    clients.insert(c.id, c);
                }
            }
            let mut totals: HashMap<String, u64> = HashMap::new();
            let mut vram = 0;
            for c in clients.values() {
                vram += c.vram_kib;
                for (e, ns) in &c.engines { *totals.entry(e.clone()).or_default() += ns; }
            }
            let percent = match self.prev.get(&pid) {
                Some(old) if dt > 0.0 => totals.iter()
                    .map(|(e, ns)| ns.saturating_sub(old.get(e).copied().unwrap_or(*ns)) as f64 / (dt * 1e9) * 100.0)
                    .fold(0.0, f64::max).min(100.0),
                _ => 0.0,
            };
            self.prev.insert(pid, totals);
            out.insert(pid, GpuUse { percent, vram_kib: vram });
        }
        self.fds.retain(|p, _| seen.contains(p));
        self.prev.retain(|p, _| seen.contains(p));
        self.held = out.clone();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FDINFO: &str = "pos:\t0\nflags:\t02100002\ndrm-driver:\tamdgpu\ndrm-client-id:\t32\ndrm-engine-gfx:\t1000000000 ns\ndrm-engine-compute:\t200 ns\ndrm-engine-capacity-gfx:\t1\ndrm-memory-vram:\t2048 KiB\ndrm-memory-gtt:\t99999 KiB\n";

    #[test]
    fn parses_engines_memory_and_ignores_capacity() {
        let c = parse_drm_fdinfo(FDINFO).unwrap();
        assert_eq!(c.id, 32);
        assert_eq!(c.engines.len(), 2);
        assert_eq!(c.engines["gfx"], 1_000_000_000);
        assert_eq!(c.vram_kib, 2048);
    }

    #[test]
    fn non_drm_fdinfo_is_rejected() {
        assert_eq!(parse_drm_fdinfo("pos:\t0\nflags:\t0100000\n"), None);
        assert_eq!(parse_drm_fdinfo("drm-driver:\tamdgpu\n"), None); // no client id
    }

    /// A fake /proc with one process holding two fds on the same DRM client.
    fn fake_proc(root: &Path, gfx_ns: u64) {
        let fdinfo = root.join("100/fdinfo");
        let fd = root.join("100/fd");
        fs::create_dir_all(&fdinfo).unwrap();
        fs::create_dir_all(&fd).unwrap();
        for n in ["5", "6"] {
            let _ = fs::remove_file(fd.join(n));
            std::os::unix::fs::symlink("/dev/dri/renderD128", fd.join(n)).unwrap();
            fs::write(fdinfo.join(n), format!("drm-driver:\tamdgpu\ndrm-client-id:\t7\ndrm-engine-gfx:\t{gfx_ns} ns\ndrm-memory-vram:\t1000 KiB\n")).unwrap();
        }
        let _ = fs::remove_file(fd.join("7"));
        std::os::unix::fs::symlink("/tmp/not-a-gpu", fd.join("7")).unwrap();
    }

    #[test]
    fn utilisation_between_ticks_counts_a_client_once() {
        let root = std::env::temp_dir().join(format!("tm-gpuproc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fake_proc(&root, 1_000_000_000);
        let mut s = GpuProcScanner::default();
        let procs = [(100, 1, 1000), (200, 1, 0)]; // pid 200 belongs to another user
        let first = s.scan(&root, &procs, 1000, 1.0);
        assert_eq!(first[&100], GpuUse { percent: 0.0, vram_kib: 1000 }, "no baseline yet; vram counted once, not per fd");
        assert!(!first.contains_key(&200));
        assert_eq!(s.fds[&100].reps, vec![5], "two fds of one client -> one representative");
        // The next scan only repeats the held value (measuring is every other scan)...
        fake_proc(&root, 1_250_000_000);
        let held = s.scan(&root, &procs, 1000, 1.0);
        assert_eq!(held[&100], first[&100]);
        // ...and the one after measures across both: +0.5 s of gfx time over 2 s = 25 %.
        fake_proc(&root, 1_500_000_000);
        let third = s.scan(&root, &procs, 1000, 1.0);
        assert!((third[&100].percent - 25.0).abs() < 1e-9, "{:?}", third[&100]);
        // a process that exits is dropped from the held results at once...
        assert!(s.scan(&root, &[], 1000, 1.0).is_empty());
        // ...and its bookkeeping is released at the next real measurement
        assert!(s.scan(&root, &[], 1000, 1.0).is_empty());
        assert!(s.prev.is_empty() && s.fds.is_empty());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn live_scan_does_not_panic() {
        let mut s = GpuProcScanner::default();
        let uid = unsafe { libc::getuid() };
        let me = std::process::id();
        let r = s.scan(Path::new("/proc"), &[(me, 1, uid)], uid, 1.0);
        assert!(r.is_empty() || r[&me].percent >= 0.0); // this test process holds no GPU fds
    }
}
