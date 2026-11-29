//! Human-readable formatting for the UI.

/// Binary-unit size, e.g. `1.4 GB`.
pub fn bytes(b: f64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (b.max(0.0), 0);
    while v >= 1024.0 && i < U.len() - 1 { v /= 1024.0; i += 1; }
    if i == 0 { format!("{v:.0} B") } else { format!("{v:.1} {}", U[i]) }
}

pub fn rate(bytes_per_sec: f64) -> String {
    format!("{}/s", bytes(bytes_per_sec))
}

/// Network throughput as bits per second, e.g. `12.3 Mbps` (decimal units, like Task Manager).
pub fn bits(bytes_per_sec: f64) -> String {
    let b = bytes_per_sec.max(0.0) * 8.0;
    if b >= 1e9 { format!("{:.1} Gbps", b / 1e9) }
    else if b >= 1e6 { format!("{:.1} Mbps", b / 1e6) }
    else if b >= 1e3 { format!("{:.0} Kbps", b / 1e3) }
    else { format!("{b:.0} bps") }
}

pub fn ghz(mhz: f64) -> String {
    format!("{:.2} GHz", mhz / 1000.0)
}

/// `D:HH:MM:SS`, the format Task Manager uses for "Up time".
pub fn uptime(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}:{:02}:{:02}", s / 86400, s / 3600 % 24, s / 60 % 60, s % 60)
}

pub fn kib(kib: u64) -> String {
    bytes(kib as f64 * 1024.0)
}

/// Round up to a "nice" 1/2/5 × 10ⁿ value, for auto-scaled graph axes.
pub fn nice_ceil(v: f64) -> f64 {
    if v <= 0.0 { return 1.0; }
    let mag = 10f64.powf(v.log10().floor());
    let f = v / mag;
    let nice = if f <= 1.0 { 1.0 } else if f <= 2.0 { 2.0 } else if f <= 5.0 { 5.0 } else { 10.0 };
    nice * mag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(1536.0), "1.5 KB");
        assert_eq!(bytes(8573157376.0), "8.0 GB");
        assert_eq!(bytes(-5.0), "0 B");
        assert_eq!(rate(2048.0), "2.0 KB/s");
        assert_eq!(kib(1024), "1.0 MB");
    }

    #[test]
    fn bit_rates() {
        assert_eq!(bits(0.0), "0 bps");
        assert_eq!(bits(125.0), "1 Kbps");
        assert_eq!(bits(125_000.0), "1.0 Mbps");
        assert_eq!(bits(125_000_000.0), "1.0 Gbps");
    }

    #[test]
    fn times_and_clocks() {
        assert_eq!(uptime(0.0), "0:00:00:00");
        assert_eq!(uptime(4678020.48), "54:03:27:00");
        assert_eq!(ghz(3726.25), "3.73 GHz");
    }

    #[test]
    fn nice_ceiling() {
        assert_eq!(nice_ceil(0.0), 1.0);
        assert_eq!(nice_ceil(0.3), 0.5);
        assert_eq!(nice_ceil(1.0), 1.0);
        assert_eq!(nice_ceil(3.0), 5.0);
        assert_eq!(nice_ceil(70.0), 100.0);
        assert_eq!(nice_ceil(1_200_000.0), 2_000_000.0);
    }
}
