use std::{path::Path, time::Instant};
fn main() {
    let mut sc = tm_core::process::ProcessScanner::default();
    sc.scan(Path::new("/proc")); // populate cache
    let t = Instant::now();
    let n = 50;
    let mut count = 0;
    for _ in 0..n { count = sc.scan(Path::new("/proc")).len(); }
    println!("{count} processes, {:.2} ms per steady-state scan", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
}
