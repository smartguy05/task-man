//! Benchmark the /proc scanner: `cargo run --release -p tm-core --example bench_scan`.
use std::{path::Path, time::Instant};
fn main() {
    let mut sc = tm_core::process::ProcessScanner::default();
    sc.scan(Path::new("/proc")); // populate cache
    let t = Instant::now();
    let n = 50;
    let mut count = 0;
    for _ in 0..n { count = sc.scan(Path::new("/proc")).len(); }
    println!("{count} processes, {:.2} ms per steady-state scan", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
    bench_tick();
}

// A whole sampler tick (scan + rates + GPU + disks + net ...), with and without processes.
fn bench_tick() {
    use tm_core::sampler::{StaticInfo, SystemSampler};
    let info = StaticInfo::gather();
    let mut s = SystemSampler::new(&info);
    for want in [true, false] {
        s.tick(want, true);
        let t = std::time::Instant::now();
        let n = 40;
        for _ in 0..n { s.tick(want, true); }
        println!("tick(want_processes={want}): {:.2} ms", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }
}
