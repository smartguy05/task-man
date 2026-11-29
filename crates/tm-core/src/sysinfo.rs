//! Static CPU info, live CPU frequency, uptime and pressure-stall (PSI) readings.
use std::{collections::HashSet, fs, path::Path};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuInfo {
    pub model: String,
    pub logical: usize,
    pub cores: usize,
    pub sockets: usize,
    pub l1_kib: u64,
    pub l2_kib: u64,
    pub l3_kib: u64,
    pub max_mhz: Option<u32>,
}

/// (model, logical, cores_per_socket, sockets) from `/proc/cpuinfo`.
pub fn parse_cpuinfo(text: &str) -> (String, usize, usize, usize) {
    let (mut model, mut logical, mut cores) = (String::new(), 0, 0);
    let mut sockets = HashSet::new();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        match k.trim() {
            "model name" if model.is_empty() => model = v.to_string(),
            "processor" => logical += 1,
            "cpu cores" => cores = v.parse().unwrap_or(cores),
            "physical id" => { sockets.insert(v.to_string()); }
            _ => {}
        }
    }
    (model, logical, cores, sockets.len().max(1))
}

/// Parse sizes such as "512K", "16384K", "32M".
pub fn parse_cache_size_kib(s: &str) -> Option<u64> {
    let s = s.trim();
    let (n, mul) = match s.chars().last()? {
        'K' => (&s[..s.len() - 1], 1),
        'M' => (&s[..s.len() - 1], 1024),
        'G' => (&s[..s.len() - 1], 1024 * 1024),
        _ => (s, 1),
    };
    n.parse::<u64>().ok().map(|v| v * mul)
}

/// Total cache of a level across the machine: sum each *distinct* instance once
/// (instances are identified by their `shared_cpu_list`).
pub fn cache_total_kib(cpu_root: &Path, level: u32) -> u64 {
    let mut seen = HashSet::new();
    let mut total = 0;
    let Ok(rd) = fs::read_dir(cpu_root) else { return 0 };
    for cpu in rd.filter_map(|e| e.ok()) {
        let n = cpu.file_name().to_string_lossy().into_owned();
        if !n.strip_prefix("cpu").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())) { continue; }
        for idx in 0..8 {
            let d = cpu.path().join(format!("cache/index{idx}"));
            let Ok(lv) = fs::read_to_string(d.join("level")) else { continue };
            let ty = fs::read_to_string(d.join("type")).unwrap_or_default();
            if lv.trim() != level.to_string() || ty.trim() == "Instruction" { continue; }
            let shared = fs::read_to_string(d.join("shared_cpu_list")).unwrap_or_default();
            if seen.insert((idx, shared.trim().to_string())) {
                total += fs::read_to_string(d.join("size")).ok().and_then(|s| parse_cache_size_kib(&s)).unwrap_or(0);
            }
        }
    }
    total
}

pub fn read_cpuinfo() -> CpuInfo {
    let text = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let (model, logical, cores, sockets) = parse_cpuinfo(&text);
    let root = Path::new("/sys/devices/system/cpu");
    CpuInfo {
        model, logical, cores: if cores == 0 { logical } else { cores }, sockets,
        l1_kib: cache_total_kib(root, 1), l2_kib: cache_total_kib(root, 2), l3_kib: cache_total_kib(root, 3),
        max_mhz: fs::read_to_string(root.join("cpu0/cpufreq/cpuinfo_max_freq")).ok()
            .and_then(|s| s.trim().parse::<u32>().ok()).map(|khz| khz / 1000),
    }
}

/// Average current frequency across all CPUs in MHz.
pub fn cpu_mhz_avg() -> Option<f64> {
    let rd = fs::read_dir("/sys/devices/system/cpu").ok()?;
    let v: Vec<f64> = rd
        .filter_map(|e| fs::read_to_string(e.ok()?.path().join("cpufreq/scaling_cur_freq")).ok()?.trim().parse::<f64>().ok())
        .collect();
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64 / 1000.0)
}

/// The per-CPU `scaling_cur_freq` files, opened once: re-listing `/sys/devices/system/cpu`
/// and failing to open the ~40 entries without cpufreq cost more than reading the values.
pub struct CpuFreq {
    files: Vec<fs::File>,
}

impl CpuFreq {
    pub fn open() -> Self {
        let mut cpus: Vec<(u32, fs::File)> = fs::read_dir("/sys/devices/system/cpu").into_iter().flatten().filter_map(|e| {
            let e = e.ok()?;
            let n: u32 = e.file_name().to_str()?.strip_prefix("cpu")?.parse().ok()?;
            Some((n, fs::File::open(e.path().join("cpufreq/scaling_cur_freq")).ok()?))
        }).collect();
        cpus.sort_by_key(|c| c.0);
        Self { files: cpus.into_iter().map(|c| c.1).collect() }
    }

    /// Average current frequency in MHz across the CPUs that report one.
    pub fn avg_mhz(&self) -> Option<f64> {
        use std::os::unix::fs::FileExt;
        let mut buf = [0u8; 32];
        let v: Vec<f64> = self.files.iter()
            .filter_map(|f| { let n = f.read_at(&mut buf, 0).ok()?; std::str::from_utf8(&buf[..n]).ok()?.trim().parse::<f64>().ok() })
            .collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64 / 1000.0)
    }
}

pub fn uptime_secs() -> Option<f64> {
    fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()
}

/// Pressure-stall information: percent of the last 10 s that tasks stalled.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Psi {
    pub some_avg10: f64,
    pub full_avg10: Option<f64>,
}

pub fn parse_psi(text: &str) -> Psi {
    let avg10 = |kind: &str| {
        text.lines().find(|l| l.starts_with(kind))?
            .split_whitespace().find_map(|t| t.strip_prefix("avg10=")?.parse::<f64>().ok())
    };
    Psi { some_avg10: avg10("some").unwrap_or(0.0), full_avg10: avg10("full") }
}

pub fn read_psi(resource: &str) -> Option<Psi> {
    fs::read_to_string(format!("/proc/pressure/{resource}")).ok().map(|t| parse_psi(&t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpuinfo_parsing() {
        let t = "processor\t: 0\nmodel name\t: AMD Ryzen 9\nphysical id\t: 0\ncpu cores\t: 12\n\nprocessor\t: 1\nmodel name\t: AMD Ryzen 9\nphysical id\t: 0\ncpu cores\t: 12\n";
        assert_eq!(parse_cpuinfo(t), ("AMD Ryzen 9".to_string(), 2, 12, 1));
        assert_eq!(parse_cpuinfo("").3, 1); // sockets never 0
    }

    #[test]
    fn cache_sizes() {
        assert_eq!(parse_cache_size_kib("512K"), Some(512));
        assert_eq!(parse_cache_size_kib("16384K\n"), Some(16384));
        assert_eq!(parse_cache_size_kib("32M"), Some(32768));
        assert_eq!(parse_cache_size_kib("x"), None);
    }

    #[test]
    fn cache_total_counts_each_instance_once() {
        let root = std::env::temp_dir().join(format!("tm-cache-{}", std::process::id()));
        for (cpu, l2_shared) in [(0, "0-1"), (1, "0-1"), (2, "2-3"), (3, "2-3")] {
            let d = root.join(format!("cpu{cpu}/cache/index2"));
            fs::create_dir_all(&d).unwrap();
            for (f, v) in [("level", "2"), ("type", "Unified"), ("size", "512K"), ("shared_cpu_list", l2_shared)] {
                fs::write(d.join(f), format!("{v}\n")).unwrap();
            }
        }
        assert_eq!(cache_total_kib(&root, 2), 1024); // two distinct L2 instances
        assert_eq!(cache_total_kib(&root, 3), 0);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn psi_parsing() {
        let p = parse_psi("some avg10=1.50 avg60=0.00 avg300=0.00 total=5\nfull avg10=0.25 avg60=0.00 avg300=0.00 total=1\n");
        assert_eq!(p, Psi { some_avg10: 1.5, full_avg10: Some(0.25) });
        assert_eq!(parse_psi("some avg10=2.00 avg60=0 avg300=0 total=1\n").full_avg10, None); // cpu has no "full" line pre-5.13
    }

    #[test]
    fn cached_cpufreq_handles_agree_with_the_directory_scan() {
        let (cached, scanned) = (CpuFreq::open().avg_mhz(), cpu_mhz_avg());
        match (cached, scanned) {
            (Some(a), Some(b)) => assert!((a - b).abs() < 1500.0, "{a} vs {b}"), // frequencies move between reads
            (None, None) => {} // no cpufreq on this machine
            other => panic!("one path found cpufreq and the other did not: {other:?}"),
        }
    }

    #[test]
    fn live_values_are_sane() {
        let c = read_cpuinfo();
        assert!(c.logical > 0 && c.cores > 0 && !c.model.is_empty());
        assert!(uptime_secs().unwrap() > 0.0);
    }
}
