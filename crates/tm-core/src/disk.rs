//! Disk counters (`/proc/diskstats`) and static device info (`/sys/block`).
use std::{fs, path::{Path, PathBuf}};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskCounters {
    pub name: String,
    pub sectors_read: u64,
    pub sectors_written: u64,
    /// Milliseconds the device spent doing I/O (cumulative) — basis for "active time".
    pub io_ms: u64,
}

pub fn parse_diskstats(text: &str) -> Vec<DiskCounters> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            Some(DiskCounters {
                name: f.get(2)?.to_string(),
                sectors_read: f.get(5)?.parse().ok()?,
                sectors_written: f.get(9)?.parse().ok()?,
                io_ms: f.get(12)?.parse().ok()?,
            })
        })
        .collect()
}

/// One device's `/sys/block/<dev>/stat`: the same counters as a `/proc/diskstats` line minus the
/// `major minor name` prefix. Reading just our few real disks is far cheaper than making the
/// kernel format every loop/ram device (~0.4 ms vs ~0.03 ms per sample).
pub fn parse_block_stat(name: &str, text: &str) -> Option<DiskCounters> {
    let mut f = text.split_whitespace();
    // reads, merged, sectors_read, ms, writes, merged, sectors_written, ms, in_flight, io_ms
    let sectors_read = f.nth(2)?.parse().ok()?;
    let sectors_written = f.nth(3)?.parse().ok()?;
    let io_ms = f.nth(2)?.parse().ok()?;
    Some(DiskCounters { name: name.to_string(), sectors_read, sectors_written, io_ms })
}

/// Like [`parse_diskstats`] but only for the named devices: `/proc/diskstats` lists dozens of
/// loop/ram devices we throw away, and allocating a `String` for each showed up in profiles.
pub fn parse_diskstats_for(text: &str, wanted: &[String]) -> Vec<DiskCounters> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let name = f.nth(2)?;
            if !wanted.iter().any(|w| w == name) { return None; }
            let sectors_read = f.nth(2)?.parse().ok()?;
            let sectors_written = f.nth(3)?.parse().ok()?;
            let io_ms = f.nth(2)?.parse().ok()?;
            Some(DiskCounters { name: name.to_string(), sectors_read, sectors_written, io_ms })
        })
        .collect()
}

/// Whole physical disks only (no partitions, loop, ram, zram, device-mapper, optical).
pub fn is_physical(name: &str) -> bool {
    !["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"].iter().any(|p| name.starts_with(p))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskKind { Nvme, Ssd, Hdd }

impl DiskKind {
    pub fn label(&self) -> &'static str {
        match self { DiskKind::Nvme => "NVMe", DiskKind::Ssd => "SSD", DiskKind::Hdd => "HDD" }
    }
}

#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub name: String,
    pub model: String,
    pub size_bytes: u64,
    pub kind: DiskKind,
    /// `temp1_input` of the drive's hwmon device, when it has one (NVMe).
    pub temp_path: Option<PathBuf>,
}

fn read_trim(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

/// List physical disks under a `/sys/block`-shaped root.
pub fn list_disks(sys_block: &Path) -> Vec<DiskInfo> {
    let Ok(rd) = fs::read_dir(sys_block) else { return vec![] };
    let mut v: Vec<DiskInfo> = rd
        .filter_map(|e| {
            let name = e.ok()?.file_name().to_str()?.to_string();
            if !is_physical(&name) { return None; }
            let d = sys_block.join(&name);
            let sectors: u64 = read_trim(d.join("size"))?.parse().ok()?;
            if sectors == 0 { return None; }
            let rotational = read_trim(d.join("queue/rotational")).as_deref() == Some("1");
            let kind = if name.starts_with("nvme") { DiskKind::Nvme } else if rotational { DiskKind::Hdd } else { DiskKind::Ssd };
            let temp_path = fs::read_dir(d.join("device")).ok().and_then(|rd| {
                rd.filter_map(|e| e.ok()).find(|e| e.file_name().to_string_lossy().starts_with("hwmon"))
                    .map(|e| e.path().join("temp1_input"))
            }).filter(|p| p.exists());
            Some(DiskInfo {
                model: read_trim(d.join("device/model")).map(|m| m.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default(),
                name, size_bytes: sectors * 512, kind, temp_path,
            })
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// (active %, read B/s, write B/s) between two counter samples.
pub fn rates(prev: &DiskCounters, now: &DiskCounters, dt: f64) -> (f64, f64, f64) {
    if dt <= 0.0 { return (0.0, 0.0, 0.0); }
    let active = (now.io_ms.saturating_sub(prev.io_ms) as f64 / (dt * 1000.0) * 100.0).clamp(0.0, 100.0);
    let r = now.sectors_read.saturating_sub(prev.sectors_read) as f64 * 512.0 / dt;
    let w = now.sectors_written.saturating_sub(prev.sectors_written) as f64 * 512.0 / dt;
    (active, r, w)
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: &str = "   8       0 sda 374687 100 10186976 134960 1 2 3 4 0 589770 99\n   8       1 sda1 517 0 24088 0 0 0 0 0 0 1325 0\n 259       0 nvme0n1 5927 0 365399 4 0 0 80 1 0 486 0\n";

    #[test]
    fn parses_counters() {
        let v = parse_diskstats(F);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0], DiskCounters { name: "sda".into(), sectors_read: 10186976, sectors_written: 3, io_ms: 589770 });
    }

    #[test]
    fn filtered_parse_matches_the_full_parse() {
        let wanted = vec!["sda".to_string(), "nvme0n1".to_string()];
        let full: Vec<_> = parse_diskstats(F).into_iter().filter(|d| wanted.contains(&d.name)).collect();
        assert_eq!(parse_diskstats_for(F, &wanted), full);
        assert_eq!(parse_diskstats_for(F, &wanted).len(), 2);
        assert!(parse_diskstats_for(F, &[]).is_empty());
        assert!(parse_diskstats_for("garbage line\n", &wanted).is_empty());
    }

    #[test]
    fn block_stat_matches_the_diskstats_line_for_the_same_device() {
        // the diskstats line for sda in F, and the same counters as a /sys/block/sda/stat file
        let stat = "  374687 100 10186976 134960 1 2 3 4 0 589770 99\n";
        let from_stat = parse_block_stat("sda", stat).unwrap();
        let from_diskstats = parse_diskstats(F).into_iter().find(|d| d.name == "sda").unwrap();
        assert_eq!(from_stat, from_diskstats);
        assert!(parse_block_stat("x", "garbage").is_none());
        assert!(parse_block_stat("x", "").is_none());
    }

    #[test]
    fn live_block_stat_agrees_with_proc_diskstats() {
        for d in list_disks(Path::new("/sys/block")) {
            let (Some(a), Ok(text)) = (
                std::fs::read_to_string("/proc/diskstats").ok().and_then(|t| parse_diskstats(&t).into_iter().find(|x| x.name == d.name)),
                std::fs::read_to_string(format!("/sys/block/{}/stat", d.name)),
            ) else { continue };
            let b = parse_block_stat(&d.name, &text).expect("parse live stat");
            // counters only grow, and the two reads are microseconds apart
            assert!(b.sectors_read >= a.sectors_read && b.sectors_written >= a.sectors_written && b.io_ms >= a.io_ms, "{a:?} vs {b:?}");
            assert!(b.sectors_read - a.sectors_read < 10_000_000);
        }
    }

    #[test]
    fn physical_filter() {
        for n in ["loop3", "ram0", "zram0", "dm-1", "sr0"] { assert!(!is_physical(n), "{n}"); }
        for n in ["sda", "nvme0n1", "vda", "mmcblk0"] { assert!(is_physical(n), "{n}"); }
    }

    #[test]
    fn rate_maths() {
        let a = DiskCounters { name: "x".into(), sectors_read: 0, sectors_written: 0, io_ms: 0 };
        let b = DiskCounters { name: "x".into(), sectors_read: 2048, sectors_written: 1024, io_ms: 500 };
        let (act, r, w) = rates(&a, &b, 1.0);
        assert!((act - 50.0).abs() < 1e-9 && (r - 1_048_576.0).abs() < 1e-6 && (w - 524_288.0).abs() < 1e-6);
        assert_eq!(rates(&a, &b, 0.0), (0.0, 0.0, 0.0));
        // counter going backwards (device reset) must not underflow or exceed 100%
        assert_eq!(rates(&b, &a, 1.0), (0.0, 0.0, 0.0));
    }

    #[test]
    fn live_disks_are_listed() {
        let d = list_disks(Path::new("/sys/block"));
        assert!(d.iter().all(|x| is_physical(&x.name) && x.size_bytes > 0));
    }
}
