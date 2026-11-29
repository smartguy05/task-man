use std::path::Path;
use tm_core::{disk, gpu, hwmon, sysinfo};
fn main() {
    let c = sysinfo::read_cpuinfo();
    println!("{c:?}\nmhz={:?} temp={:?} up={:?} psi(mem)={:?}", sysinfo::cpu_mhz_avg(), hwmon::cpu_temp_c(Path::new("/sys/class/hwmon")), sysinfo::uptime_secs(), sysinfo::read_psi("memory"));
    for d in disk::list_disks(Path::new("/sys/block")) {
        println!("{:8} {:5} {:>6.0} GB {:?} temp={:?}", d.name, d.kind.label(), d.size_bytes as f64 / 1e9, d.model, d.temp_path.as_deref().and_then(hwmon::read_temp_c));
    }
    for g in gpu::discover(Path::new("/sys/class/drm"), &gpu::load_pci_ids()) {
        println!("{} {} [{}]\n{:?}", g.card, g.name, g.driver, gpu::sample(&g));
    }
    for n in tm_core::net::read_net_dev().unwrap().iter().filter(|n| !tm_core::net::is_virtual(&n.name)) {
        println!("{:?}", tm_core::net::iface_info(Path::new("/sys/class/net"), &n.name));
    }
}
