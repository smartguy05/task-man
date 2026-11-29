//! One-stop sampler: gathers every metric into a single `Tick` per call.
use crate::{
    cpu::{self, CpuSnapshot},
    disk::{self, DiskCounters, DiskInfo},
    gpu::{self, GpuInfo, GpuSample},
    gpu_proc::GpuProcScanner,
    hwmon,
    mem::{self, MemInfo},
    net::{self, IfaceStats, NetInfo},
    process::{self, ProcessSample, ProcessScanner, ProcessSampler},
    sysinfo::{self, CpuInfo, Psi},
};
use std::{collections::HashMap, path::Path, time::Instant};

/// Things that don't change while the app runs (decides which pages exist).
#[derive(Debug, Clone)]
pub struct StaticInfo {
    pub cpu: CpuInfo,
    pub mem_total_kib: u64,
    pub disks: Vec<DiskInfo>,
    pub nets: Vec<NetInfo>,
    pub gpus: Vec<GpuInfo>,
}

impl StaticInfo {
    pub fn gather() -> Self {
        let nets = net::read_net_dev().unwrap_or_default().into_iter()
            .filter(|n| !net::is_virtual(&n.name))
            .map(|n| net::iface_info(Path::new("/sys/class/net"), &n.name))
            .collect();
        Self {
            cpu: sysinfo::read_cpuinfo(),
            mem_total_kib: mem::read_meminfo().map(|m| m.total).unwrap_or(0),
            disks: disk::list_disks(Path::new("/sys/block")),
            nets,
            gpus: {
                let mut g = gpu::discover(Path::new("/sys/class/drm"), &gpu::load_pci_ids());
                g.extend(gpu::nvidia::discover());
                g
            },
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiskTick { pub name: String, pub active_percent: f64, pub read_bps: f64, pub write_bps: f64, pub temp_c: Option<f64> }
#[derive(Debug, Clone, Default)]
pub struct NetTick { pub name: String, pub rx_bps: f64, pub tx_bps: f64 }
#[derive(Debug, Clone, Default)]
pub struct GpuTick { pub card: String, pub s: GpuSample }

#[derive(Debug, Clone, Default)]
pub struct Tick {
    pub cpu_percent: f64,
    pub per_core: Vec<f64>,
    pub cpu_mhz: Option<f64>,
    pub cpu_temp_c: Option<f64>,
    pub mem: MemInfo,
    pub mem_psi: Option<Psi>,
    pub disks: Vec<DiskTick>,
    pub nets: Vec<NetTick>,
    pub gpus: Vec<GpuTick>,
    pub processes: Vec<ProcessSample>,
    pub process_count: usize,
    pub thread_count: u64,
    pub uptime_secs: f64,
    /// Whether the hardware extras (GPU, CPU frequency/temperature, drive temperatures, pressure)
    /// were sampled this tick; they are only read while the Performance tab is visible.
    pub details: bool,
    /// Set when the set of disks or network interfaces changed (hot-plug): the UI should rebuild.
    pub new_info: Option<StaticInfo>,
}

/// Refresh drive temperatures every this many ticks.
const DISK_TEMP_EVERY: u64 = 10;

/// Per-section timing, compiled in only with `--features trace` (see examples/bench_ticks.rs).
#[cfg(feature = "trace")]
pub static TRACE: std::sync::Mutex<Vec<(&'static str, u128)>> = std::sync::Mutex::new(Vec::new());

#[cfg(feature = "trace")]
macro_rules! sect {
    ($name:expr, $e:expr) => {{
        let t0 = std::time::Instant::now();
        let r = $e;
        let us = t0.elapsed().as_micros();
        let mut g = TRACE.lock().unwrap();
        match g.iter_mut().find(|x| x.0 == $name) { Some(x) => x.1 += us, None => g.push(($name, us)) }
        r
    }};
}

#[cfg(not(feature = "trace"))]
macro_rules! sect {
    ($name:expr, $e:expr) => { $e };
}

pub struct SystemSampler {
    info: StaticInfo,
    scanner: ProcessScanner,
    procs: ProcessSampler,
    prev_cpu: CpuSnapshot,
    prev_disks: HashMap<String, DiskCounters>,
    prev_nets: HashMap<String, IfaceStats>,
    last: Instant,
    last_scan: Instant,
    ticks: u64,
    /// Drive temperatures, refreshed every few ticks: an NVMe read asks the device (~3 ms each).
    disk_temps: HashMap<String, Option<f64>>,
    temps_at: u64,
    cpufreq: sysinfo::CpuFreq,
    gpu_proc: GpuProcScanner,
    my_uid: u32,
}

impl SystemSampler {
    /// Takes the baseline readings so the first `tick` already has meaningful rates.
    pub fn new(info: &StaticInfo) -> Self {
        let mut s = Self {
            info: info.clone(),
            scanner: ProcessScanner::default(),
            procs: ProcessSampler::default(),
            prev_cpu: cpu::read_snapshot().unwrap_or_default(),
            prev_disks: HashMap::new(),
            prev_nets: HashMap::new(),
            last: Instant::now(),
            last_scan: Instant::now(),
            ticks: 0,
            disk_temps: HashMap::new(),
            temps_at: 0,
            cpufreq: sysinfo::CpuFreq::open(),
            gpu_proc: GpuProcScanner::default(),
            // SAFETY: getuid has no preconditions.
            my_uid: unsafe { libc::getuid() },
        };
        s.procs.sample(s.scanner.scan(Path::new("/proc")), s.prev_cpu.total.total(), 1.0);
        s.prev_disks = s.read_disks();
        s.prev_nets = Self::read_nets();
        s
    }

    fn read_disks(&self) -> HashMap<String, DiskCounters> {
        let names: Vec<String> = self.info.disks.iter().map(|d| d.name.clone()).collect();
        std::fs::read_to_string("/proc/diskstats").map(|t| disk::parse_diskstats_for(&t, &names)).unwrap_or_default()
            .into_iter().map(|d| (d.name.clone(), d)).collect()
    }
    fn read_nets() -> HashMap<String, IfaceStats> {
        net::read_net_dev().unwrap_or_default().into_iter().map(|n| (n.name.clone(), n)).collect()
    }

    /// Sample everything that is needed. Scanning every process is the expensive part, so it only
    /// happens when `want_processes` (a process table is on screen), otherwise just the counts are
    /// filled in. The hardware extras (GPU, CPU frequency and temperature, drive temperatures,
    /// memory pressure) are read only when `want_details` (the Performance tab is on screen).
    pub fn tick(&mut self, want_processes: bool, want_details: bool) -> Tick {
        self.ticks += 1;
        let dt = std::mem::replace(&mut self.last, Instant::now()).elapsed().as_secs_f64();
        let mut t = Tick { details: want_details, ..Default::default() };

        if let Ok(now) = sect!("cpu_snapshot", cpu::read_snapshot()) {
            t.cpu_percent = now.total.utilisation_since(&self.prev_cpu.total);
            t.per_core = now.cores.iter().zip(&self.prev_cpu.cores).map(|(n, p)| n.utilisation_since(p)).collect();
            if want_processes {
                let scan_dt = std::mem::replace(&mut self.last_scan, Instant::now()).elapsed().as_secs_f64();
                let raw = sect!("proc_scan", self.scanner.scan(Path::new("/proc")));
                t.process_count = raw.len();
                t.thread_count = raw.iter().map(|p| p.threads as u64).sum();
                // Per-process GPU use comes from generic DRM fdinfo, so any DRM driver works.
                let gpu = if !Path::new("/dev/dri").exists() { HashMap::new() } else {
                    let ids: Vec<(u32, u64, u32)> = raw.iter().map(|p| (p.pid, p.start_time, p.uid)).collect();
                    sect!("gpu_proc", self.gpu_proc.scan(Path::new("/proc"), &ids, self.my_uid, scan_dt))
                };
                // Rates are measured over the time since the previous *scan* (which may span
                // several ticks if no process table was visible).
                t.processes = sect!("proc_sample", self.procs.sample(raw, now.total.total(), scan_dt));
                for p in &mut t.processes {
                    if let Some(g) = gpu.get(&p.raw.pid) { (p.gpu_percent, p.gpu_vram_kib) = (g.percent, g.vram_kib); }
                }
            } else {
                t.process_count = sect!("count_pids", process::count_pids(Path::new("/proc")));
                t.thread_count = process::thread_total().unwrap_or(0);
            }
            self.prev_cpu = now;
        }
        if want_details {
            t.cpu_mhz = sect!("cpu_mhz", self.cpufreq.avg_mhz());
            t.cpu_temp_c = sect!("cpu_temp", hwmon::cpu_temp_c(Path::new("/sys/class/hwmon")));
        }
        t.mem = sect!("meminfo", mem::read_meminfo().unwrap_or_default());
        if want_details { t.mem_psi = sect!("psi", sysinfo::read_psi("memory")); }
        t.uptime_secs = sysinfo::uptime_secs().unwrap_or(0.0);

        // Drive temperatures: an NVMe read asks the device (~3 ms each), so only while the
        // Performance tab is visible, and then at most every DISK_TEMP_EVERY ticks.
        if want_details && (self.ticks - self.temps_at >= DISK_TEMP_EVERY || self.disk_temps.len() != self.info.disks.len()) {
            self.temps_at = self.ticks;
            self.disk_temps = sect!("disk_temps", self.info.disks.iter()
                .map(|d| (d.name.clone(), d.temp_path.as_deref().and_then(hwmon::read_temp_c))).collect());
        }
        let disks = sect!("diskstats", self.read_disks());
        t.disks = self.info.disks.iter().map(|d| {
            let (active, r, w) = match (self.prev_disks.get(&d.name), disks.get(&d.name)) {
                (Some(p), Some(n)) => disk::rates(p, n, dt),
                _ => (0.0, 0.0, 0.0),
            };
            DiskTick { name: d.name.clone(), active_percent: active, read_bps: r, write_bps: w,
                temp_c: self.disk_temps.get(&d.name).copied().flatten() }
        }).collect();
        self.prev_disks = disks;

        let nets = sect!("netdev", Self::read_nets());
        t.nets = self.info.nets.iter().map(|i| {
            let (rx, tx) = match (self.prev_nets.get(&i.name), nets.get(&i.name)) {
                (Some(p), Some(n)) => net::rates(p, n, dt),
                _ => (0.0, 0.0),
            };
            NetTick { name: i.name.clone(), rx_bps: rx, tx_bps: tx }
        }).collect();
        self.prev_nets = nets;

        // Hot-plug: re-list disks and interfaces every few ticks (cheap sysfs reads).
        if self.ticks.is_multiple_of(5) {
            let disks = disk::list_disks(Path::new("/sys/block"));
            let nets: Vec<NetInfo> = net::read_net_dev().unwrap_or_default().into_iter().filter(|n| !net::is_virtual(&n.name))
                .map(|n| net::iface_info(Path::new("/sys/class/net"), &n.name)).collect();
            let names = |d: &[DiskInfo], n: &[NetInfo]| (d.iter().map(|x| x.name.clone()).collect::<Vec<_>>(), n.iter().map(|x| x.name.clone()).collect::<Vec<_>>());
            if names(&disks, &nets) != names(&self.info.disks, &self.info.nets) {
                self.info.disks = disks;
                self.info.nets = nets;
                t.new_info = Some(self.info.clone());
            }
        }

        if want_details {
            t.gpus = sect!("gpu_sample", self.info.gpus.iter().map(|g| GpuTick { card: g.card.clone(), s: gpu::sample(g) }).collect());
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_and_sampler_are_send() {
        fn is_send<T: Send>() {}
        is_send::<Tick>();
        is_send::<SystemSampler>(); // the app moves it onto a worker thread
    }

    #[test]
    fn live_tick_is_sane() {
        let info = StaticInfo::gather();
        let mut s = SystemSampler::new(&info);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let t = s.tick(true, true);
        assert!((0.0..=100.0).contains(&t.cpu_percent));
        assert_eq!(t.per_core.len(), info.cpu.logical);
        assert!(t.per_core.iter().all(|c| (0.0..=100.0).contains(c)));
        assert!(t.process_count > 0 && t.thread_count >= t.process_count as u64);
        assert!(!t.processes.is_empty());

        // Hardware extras are only read when asked for, and everything else still works without them.
        let lean = s.tick(true, false);
        assert!(!lean.details && lean.cpu_mhz.is_none() && lean.cpu_temp_c.is_none() && lean.mem_psi.is_none() && lean.gpus.is_empty());
        assert!(lean.mem.total > 0 && lean.disks.len() == info.disks.len() && !lean.processes.is_empty());
        let full = s.tick(false, true);
        assert!(full.details && full.mem_psi.is_some());
        assert_eq!(full.gpus.len(), info.gpus.len());

        // Without a process table on screen: no scan, but the counts are still right.
        let cheap = s.tick(false, false);
        assert!(cheap.processes.is_empty());
        assert!(cheap.process_count > 0 && cheap.thread_count >= cheap.process_count as u64);
        assert!((cheap.process_count as i64 - t.process_count as i64).abs() < 50);
        assert_eq!(t.disks.len(), info.disks.len());
        assert_eq!(t.nets.len(), info.nets.len());
        assert!(t.mem.total > 0 && t.uptime_secs > 0.0);
        assert!(t.disks.iter().all(|d| (0.0..=100.0).contains(&d.active_percent)));
    }
}
