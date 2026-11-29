//! One-stop sampler: gathers every metric into a single `Tick` per call.
use crate::{
    cpu::{self, CpuSnapshot},
    disk::{self, DiskCounters, DiskInfo},
    gpu::{self, GpuInfo, GpuSample},
    hwmon,
    mem::{self, MemInfo},
    net::{self, IfaceStats, NetInfo},
    process::{ProcessSample, ProcessScanner, ProcessSampler},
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
            gpus: gpu::discover(Path::new("/sys/class/drm"), &gpu::load_pci_ids()),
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
}

pub struct SystemSampler {
    info: StaticInfo,
    scanner: ProcessScanner,
    procs: ProcessSampler,
    prev_cpu: CpuSnapshot,
    prev_disks: HashMap<String, DiskCounters>,
    prev_nets: HashMap<String, IfaceStats>,
    last: Instant,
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
        };
        s.procs.sample(s.scanner.scan(Path::new("/proc")), s.prev_cpu.total.total(), 1.0);
        s.prev_disks = Self::read_disks();
        s.prev_nets = Self::read_nets();
        s
    }

    fn read_disks() -> HashMap<String, DiskCounters> {
        std::fs::read_to_string("/proc/diskstats").map(|t| disk::parse_diskstats(&t)).unwrap_or_default()
            .into_iter().map(|d| (d.name.clone(), d)).collect()
    }
    fn read_nets() -> HashMap<String, IfaceStats> {
        net::read_net_dev().unwrap_or_default().into_iter().map(|n| (n.name.clone(), n)).collect()
    }

    pub fn tick(&mut self) -> Tick {
        let dt = std::mem::replace(&mut self.last, Instant::now()).elapsed().as_secs_f64();
        let mut t = Tick::default();

        if let Ok(now) = cpu::read_snapshot() {
            t.cpu_percent = now.total.utilisation_since(&self.prev_cpu.total);
            t.per_core = now.cores.iter().zip(&self.prev_cpu.cores).map(|(n, p)| n.utilisation_since(p)).collect();
            let raw = self.scanner.scan(Path::new("/proc"));
            t.process_count = raw.len();
            t.thread_count = raw.iter().map(|p| p.threads as u64).sum();
            t.processes = self.procs.sample(raw, now.total.total(), dt);
            self.prev_cpu = now;
        }
        t.cpu_mhz = sysinfo::cpu_mhz_avg();
        t.cpu_temp_c = hwmon::cpu_temp_c(Path::new("/sys/class/hwmon"));
        t.mem = mem::read_meminfo().unwrap_or_default();
        t.mem_psi = sysinfo::read_psi("memory");
        t.uptime_secs = sysinfo::uptime_secs().unwrap_or(0.0);

        let disks = Self::read_disks();
        t.disks = self.info.disks.iter().map(|d| {
            let (active, r, w) = match (self.prev_disks.get(&d.name), disks.get(&d.name)) {
                (Some(p), Some(n)) => disk::rates(p, n, dt),
                _ => (0.0, 0.0, 0.0),
            };
            DiskTick { name: d.name.clone(), active_percent: active, read_bps: r, write_bps: w,
                temp_c: d.temp_path.as_deref().and_then(hwmon::read_temp_c) }
        }).collect();
        self.prev_disks = disks;

        let nets = Self::read_nets();
        t.nets = self.info.nets.iter().map(|i| {
            let (rx, tx) = match (self.prev_nets.get(&i.name), nets.get(&i.name)) {
                (Some(p), Some(n)) => net::rates(p, n, dt),
                _ => (0.0, 0.0),
            };
            NetTick { name: i.name.clone(), rx_bps: rx, tx_bps: tx }
        }).collect();
        self.prev_nets = nets;

        t.gpus = self.info.gpus.iter().map(|g| GpuTick { card: g.card.clone(), s: gpu::sample(g) }).collect();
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
        let t = s.tick();
        assert!((0.0..=100.0).contains(&t.cpu_percent));
        assert_eq!(t.per_core.len(), info.cpu.logical);
        assert!(t.per_core.iter().all(|c| (0.0..=100.0).contains(c)));
        assert!(t.process_count > 0 && t.thread_count >= t.process_count as u64);
        assert_eq!(t.disks.len(), info.disks.len());
        assert_eq!(t.nets.len(), info.nets.len());
        assert!(t.mem.total > 0 && t.uptime_secs > 0.0);
        assert!(t.disks.iter().all(|d| (0.0..=100.0).contains(&d.active_percent)));
    }
}
