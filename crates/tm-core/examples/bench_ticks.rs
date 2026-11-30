//! Per-section time of 100 full sampler ticks (needs the TRACE instrumentation).
use tm_core::sampler::{StaticInfo, SystemSampler, TRACE};
fn main() {
    let mut s = SystemSampler::new(&StaticInfo::gather());
    for _ in 0..5 { s.tick(true, true); }          // warm up: first scans are slow-path
    TRACE.lock().unwrap().clear();
    let n = 100;
    let t = std::time::Instant::now();
    for _ in 0..n { s.tick(true, true); }
    let total = t.elapsed().as_micros() as f64 / n as f64;
    let mut v = TRACE.lock().unwrap().clone();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    println!("whole tick: {:.2} ms", total / 1000.0);
    let mut sum = 0.0;
    for (name, us) in v { let ms = us as f64 / n as f64 / 1000.0; sum += ms; println!("  {name:14} {ms:6.2} ms"); }
    println!("  (sections sum {:.2} ms; the rest, {:.2} ms, is untimed glue)", sum, total / 1000.0 - sum);
}
