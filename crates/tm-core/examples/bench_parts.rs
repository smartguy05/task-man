//! Time each piece of a sampler tick: `cargo run --release -p tm-core --example bench_parts`.
use std::{path::Path, time::Instant};
use tm_core::{cpu, disk, gpu, gpu_proc, hwmon, mem, net, process, sysinfo};

fn time<T>(name: &str, mut f: impl FnMut() -> T) {
    f();
    let t = Instant::now();
    let n = 50;
    for _ in 0..n { std::hint::black_box(f()); }
    println!("{name:28} {:7.3} ms", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
}

fn main() {
    let info = tm_core::sampler::StaticInfo::gather();
    time("cpu snapshot", cpu::read_snapshot);
    time("meminfo", mem::read_meminfo);
    time("psi", || sysinfo::read_psi("memory"));
    time("cpu_mhz_avg", sysinfo::cpu_mhz_avg);
    time("cpu_temp (hwmon)", || hwmon::cpu_temp_c(Path::new("/sys/class/hwmon")));
    time("uptime", sysinfo::uptime_secs);
    time("diskstats read", || std::fs::read_to_string("/proc/diskstats").map(|t| disk::parse_diskstats(&t)));
    time("net_dev read", net::read_net_dev);
    time("nvme temps", || info.disks.iter().map(|d| d.temp_path.as_deref().and_then(hwmon::read_temp_c)).collect::<Vec<_>>());
    time("gpu sample", || info.gpus.iter().map(gpu::sample).collect::<Vec<_>>());
    time("count_pids", || process::count_pids(Path::new("/proc")));
    time("thread_total", process::thread_total);
    let mut scanner = process::ProcessScanner::default();
    let raw = scanner.scan(Path::new("/proc"));
    let uid = unsafe { libc::getuid() };
    let ids: Vec<(u32, u64, u32)> = raw.iter().map(|p| (p.pid, p.start_time, p.uid)).collect();
    println!("-- {} processes, {} are ours", raw.len(), ids.iter().filter(|p| p.2 == uid).count());
    let mut gp = gpu_proc::GpuProcScanner::default();
    time("gpu_proc scan (steady)", || gp.scan(Path::new("/proc"), &ids, uid, 1.0));
    let mut sampler = process::ProcessSampler::default();
    let total = cpu::read_snapshot().unwrap().total.total();
    time("ProcessSampler::sample", || sampler.sample(raw.clone(), total, 1.0));
    time("clone 644 RawProcess", || raw.clone());
    println!("-- the hot-plug check (runs every 5th tick):");
    time("list_disks", || disk::list_disks(Path::new("/sys/block")));
    time("iface_info (all NICs)", || info.nets.iter().map(|n| net::iface_info(Path::new("/sys/class/net"), &n.name)).collect::<Vec<_>>());
    time("pci.ids lookup (not per tick)", || gpu::lookup_system_pci_name("1002", "73ff"));
}
