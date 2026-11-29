//! Print what the samplers see on this machine — handy when a page looks wrong.
//!
//!   cargo run --release -p tm-core --example sysdump -- hw|tree|services|gpu|all
use std::{collections::BTreeMap, path::Path, time::Instant};
use tm_core::{disk, gpu, group::{classify, Section}, hwmon, net, services::{Bus, Systemd}, sysinfo};

fn hw() {
    let c = sysinfo::read_cpuinfo();
    println!("{c:?}\nmhz={:?} temp={:?} up={:?} psi(mem)={:?}", sysinfo::cpu_mhz_avg(),
        hwmon::cpu_temp_c(Path::new("/sys/class/hwmon")), sysinfo::uptime_secs(), sysinfo::read_psi("memory"));
    for d in disk::list_disks(Path::new("/sys/block")) {
        println!("{:8} {:5} {:>6.0} GB {:?} temp={:?}", d.name, d.kind.label(), d.size_bytes as f64 / 1e9, d.model,
            d.temp_path.as_deref().and_then(hwmon::read_temp_c));
    }
    for g in gpu::discover(Path::new("/sys/class/drm"), &gpu::lookup_system_pci_name) {
        println!("{} {} [{}]\n{:?}", g.card, g.name, g.driver, gpu::sample(&g));
    }
    for n in net::read_net_dev().unwrap_or_default().iter().filter(|n| !net::is_virtual(&n.name)) {
        println!("{:?}", net::iface_info(Path::new("/sys/class/net"), &n.name));
    }
}

/// How processes are split into Apps / Background / System.
fn tree() {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let mut m: BTreeMap<(u8, String), Vec<String>> = BTreeMap::new();
    for p in tm_core::process::read_all(Path::new("/proc")) {
        let c = classify(&p.cgroup, uid);
        m.entry((c.section as u8, c.label)).or_default().push(p.name);
    }
    for s in Section::ALL {
        let mut g: Vec<_> = m.iter().filter(|((i, _), _)| *i == s as u8).collect();
        println!("== {} ({} entries, {} processes)", s.title(), g.len(), g.iter().map(|(_, v)| v.len()).sum::<usize>());
        g.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
        for ((_, label), v) in g.iter().take(8) {
            println!("   {label} [{}]{}", v.len(), if v.len() == 1 { format!(" {}", v[0]) } else { String::new() });
        }
    }
}

fn services() {
    for bus in [Bus::System, Bus::Session] {
        let t = Instant::now();
        let Ok(sd) = Systemd::connect(bus) else { println!("{bus:?}: not reachable"); continue };
        let Ok(u) = sd.list_services() else { println!("{bus:?}: ListUnits failed"); continue };
        let running = u.iter().filter(|x| x.is_running()).count();
        println!("{bus:?}: {} services, {running} running, {:.0} ms", u.len(), t.elapsed().as_secs_f64() * 1000.0);
        for x in u.iter().filter(|x| x.is_running()).take(3) {
            println!("   {:32} {:8} pid={:<7} {:10} {}", x.name, x.status(), x.main_pid, x.startup, x.description);
        }
    }
}

/// Per-process GPU use (our own processes only), measured over two seconds.
fn gpu_procs() {
    use tm_core::sampler::{StaticInfo, SystemSampler};
    let mut s = SystemSampler::new(&StaticInfo::gather());
    std::thread::sleep(std::time::Duration::from_secs(1));
    s.tick(true, true);
    std::thread::sleep(std::time::Duration::from_secs(1));
    let mut p: Vec<_> = s.tick(true, true).processes.into_iter().filter(|p| p.gpu_vram_kib > 0 || p.gpu_percent > 0.0).collect();
    p.sort_by_key(|p| std::cmp::Reverse(p.gpu_vram_kib));
    println!("{} processes use the GPU (own processes only); top by VRAM:", p.len());
    for x in p.iter().take(6) { println!("   {:20} pid={:<7} gpu={:5.1}%  vram={:>8} KiB", x.raw.name, x.raw.pid, x.gpu_percent, x.gpu_vram_kib); }
}

fn main() {
    match std::env::args().nth(1).as_deref().unwrap_or("all") {
        "hw" => hw(),
        "tree" => tree(),
        "services" => services(),
        "gpu" => gpu_procs(),
        "all" => { hw(); tree(); services(); gpu_procs(); }
        other => eprintln!("unknown section {other:?}; use hw|tree|services|gpu|all"),
    }
}
