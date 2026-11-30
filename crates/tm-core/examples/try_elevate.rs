//! End-to-end check of the privileged path: raise a throwaway process's priority (nice -5),
//! which only root can do, through the same fallback the app uses. Needs the helper installed;
//! polkit will ask for your password.
//!   cargo run --release -p tm-core --example try_elevate
use std::process::Command;
use tm_core::{actions::Op, elevated::apply_with_fallback, process::read_start_time};

fn nice_of(pid: u32) -> i64 {
    let t = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    t[t.rfind(')').unwrap() + 2..].split_whitespace().nth(16).unwrap().parse().unwrap()
}

fn main() {
    let mut child = Command::new("sleep").arg("120").spawn().expect("spawn sleep");
    let pid = child.id();
    let start = read_start_time(std::path::Path::new("/proc"), pid).expect("start time");
    println!("pid {pid}: nice before = {}", nice_of(pid));
    println!("direct attempt: {:?}", Op::Nice(-5).apply(pid).map_err(|e| e.to_string()));
    println!("asking via the helper (a password dialog should appear)...");
    let r = apply_with_fallback(pid, start, &Op::Nice(-5));
    println!("result: {r:?}");
    println!("pid {pid}: nice after  = {}", nice_of(pid));
    let _ = child.kill();
    let _ = child.wait();
}
