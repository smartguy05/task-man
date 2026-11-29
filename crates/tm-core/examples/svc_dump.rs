use std::time::Instant;
use tm_core::services::{Bus, Systemd};
fn main() {
    for bus in [Bus::System, Bus::Session] {
        let t = Instant::now();
        let sd = Systemd::connect(bus).expect("connect");
        let u = sd.list_services().expect("list");
        let running = u.iter().filter(|x| x.is_running()).count();
        println!("{bus:?}: {} services, {running} running, {:.0} ms", u.len(), t.elapsed().as_secs_f64() * 1000.0);
        for x in u.iter().filter(|x| x.is_running()).take(3) { println!("   {:32} {:8} pid={:<7} {:10} {}", x.name, x.status(), x.main_pid, x.startup, x.description); }
        if let Some(x) = u.iter().find(|x| x.status() == "Failed") { println!("   failed example: {} ({})", x.name, x.sub_state); }
    }
}
