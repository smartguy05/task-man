//! Memory sampling from `/proc/meminfo` (values in KiB, as the kernel reports).
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    pub buffers: u64,
    pub cached: u64,
    pub shmem: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

impl MemInfo {
    /// "In use" as Task Manager shows it: total minus available.
    pub fn in_use(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }
    pub fn swap_used(&self) -> u64 {
        self.swap_total.saturating_sub(self.swap_free)
    }
}

pub fn parse_meminfo(text: &str) -> MemInfo {
    let map: HashMap<&str, u64> = text
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k, v.split_whitespace().next()?.parse().ok()?))
        })
        .collect();
    let g = |k: &str| map.get(k).copied().unwrap_or(0);
    MemInfo {
        total: g("MemTotal"),
        free: g("MemFree"),
        available: g("MemAvailable"),
        buffers: g("Buffers"),
        cached: g("Cached"),
        shmem: g("Shmem"),
        swap_total: g("SwapTotal"),
        swap_free: g("SwapFree"),
    }
}

pub fn read_meminfo() -> std::io::Result<MemInfo> {
    Ok(parse_meminfo(&std::fs::read_to_string("/proc/meminfo")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    const F: &str = "MemTotal:       1000 kB\nMemFree:         100 kB\nMemAvailable:    400 kB\nBuffers:          50 kB\nCached:          200 kB\nShmem:            30 kB\nSwapTotal:       500 kB\nSwapFree:        300 kB\n";

    #[test]
    fn parses_fields() {
        let m = parse_meminfo(F);
        assert_eq!(m.total, 1000);
        assert_eq!(m.in_use(), 600);
        assert_eq!(m.swap_used(), 200);
        assert_eq!(m.shmem, 30);
    }

    #[test]
    fn missing_fields_default_to_zero() {
        assert_eq!(parse_meminfo("").total, 0);
    }

    #[test]
    fn live_meminfo_is_sane() {
        let m = read_meminfo().unwrap();
        assert!(m.total > 0 && m.available <= m.total);
    }
}
