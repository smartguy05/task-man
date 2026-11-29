//! Per-interface byte counters from `/proc/net/dev`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfaceStats {
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

pub fn parse_net_dev(text: &str) -> Vec<IfaceStats> {
    text.lines()
        .skip(2)
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let f: Vec<u64> = rest.split_whitespace().filter_map(|v| v.parse().ok()).collect();
            Some(IfaceStats { name: name.trim().to_string(), rx_bytes: *f.first()?, tx_bytes: *f.get(8)? })
        })
        .collect()
}

/// Virtual interfaces hidden by default (loopback, docker, bridges, veth).
pub fn is_virtual(name: &str) -> bool {
    name == "lo" || ["docker", "br-", "veth", "virbr"].iter().any(|p| name.starts_with(p))
}

/// Static details about an interface (from `/sys/class/net/<name>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetInfo {
    pub name: String,
    pub mac: String,
    /// Link speed in Mbit/s; absent for wireless/down/virtual links.
    pub speed_mbps: Option<u32>,
    pub up: bool,
    pub wireless: bool,
    pub ipv4: Option<String>,
}

pub fn iface_info(sys_net: &std::path::Path, name: &str) -> NetInfo {
    let d = sys_net.join(name);
    let read = |f: &str| std::fs::read_to_string(d.join(f)).ok().map(|s| s.trim().to_string());
    NetInfo {
        name: name.to_string(),
        mac: read("address").unwrap_or_default(),
        speed_mbps: read("speed").and_then(|s| s.parse::<i64>().ok()).filter(|v| *v > 0).map(|v| v as u32),
        up: matches!(read("operstate").as_deref(), Some("up" | "unknown")),
        wireless: d.join("wireless").exists() || d.join("phy80211").exists(),
        ipv4: ipv4_of(name),
    }
}

/// First IPv4 address of an interface, via getifaddrs(3).
pub fn ipv4_of(name: &str) -> Option<String> {
    let mut found = None;
    // SAFETY: getifaddrs allocates a list we free with freeifaddrs; we only read
    // fields of nodes while the list is alive and check every pointer for null.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 { return None; }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET
                && std::ffi::CStr::from_ptr(ifa.ifa_name).to_str().is_ok_and(|n| n == name)
            {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                found = Some(std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)).to_string());
                break;
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    found
}

/// (rx B/s, tx B/s) between two samples of the same interface.
pub fn rates(prev: &IfaceStats, now: &IfaceStats, dt: f64) -> (f64, f64) {
    if dt <= 0.0 { return (0.0, 0.0); }
    (now.rx_bytes.saturating_sub(prev.rx_bytes) as f64 / dt, now.tx_bytes.saturating_sub(prev.tx_bytes) as f64 / dt)
}

pub fn read_net_dev() -> std::io::Result<Vec<IfaceStats>> {
    Ok(parse_net_dev(&std::fs::read_to_string("/proc/net/dev")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    const F: &str = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 100 1 0 0 0 0 0 0 100 1 0 0 0 0 0 0\n enp5s0: 5000 10 0 0 0 0 0 0 2500 5 0 0 0 0 0 0\n";

    #[test]
    fn parses_interfaces() {
        let v = parse_net_dev(F);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1], IfaceStats { name: "enp5s0".into(), rx_bytes: 5000, tx_bytes: 2500 });
    }

    #[test]
    fn rate_maths() {
        let a = IfaceStats { name: "e".into(), rx_bytes: 1000, tx_bytes: 0 };
        let b = IfaceStats { name: "e".into(), rx_bytes: 3000, tx_bytes: 500 };
        assert_eq!(rates(&a, &b, 2.0), (1000.0, 250.0));
        assert_eq!(rates(&b, &a, 1.0), (0.0, 0.0));
    }

    #[test]
    fn loopback_has_ipv4_and_info() {
        assert_eq!(ipv4_of("lo").as_deref(), Some("127.0.0.1"));
        assert_eq!(ipv4_of("definitely-not-an-iface"), None);
        let i = iface_info(std::path::Path::new("/sys/class/net"), "lo");
        assert_eq!(i.name, "lo");
    }

    #[test]
    fn filters_virtual() {
        assert!(is_virtual("veth3e69") && is_virtual("br-2c64") && is_virtual("lo"));
        assert!(!is_virtual("enp5s0"));
    }
}
