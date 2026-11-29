//! GPU discovery and sampling via DRM/amdgpu sysfs. (NVIDIA/Intel: not yet supported.)
use crate::hwmon;
use std::{fs, path::{Path, PathBuf}};

#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub card: String,
    pub name: String,
    pub driver: String,
    pub device_dir: PathBuf,
    /// Set for NVIDIA GPUs, which are read through `nvidia-smi` instead of sysfs.
    pub nvidia_index: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuSample {
    pub busy_percent: Option<f64>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub gtt_used: Option<u64>,
    pub gtt_total: Option<u64>,
    pub temp_c: Option<f64>,
    pub fan_rpm: Option<f64>,
    /// Fan speed as a percentage (NVIDIA reports this instead of RPM).
    pub fan_percent: Option<f64>,
    pub power_w: Option<f64>,
    pub sclk_mhz: Option<f64>,
    pub mclk_mhz: Option<f64>,
}

fn vendor_short(id: &str) -> &'static str {
    match id { "0x1002" => "AMD", "0x10de" => "NVIDIA", "0x8086" => "Intel", _ => "" }
}

/// Look up a PCI device name in `pci.ids` text. `vendor`/`device` are 4 hex digits, no prefix.
pub fn pci_device_name(ids: &str, vendor: &str, device: &str) -> Option<String> {
    pci_device_name_in(ids.lines(), vendor, device)
}

/// Same, over any stream of lines, stopping at the match: the real `pci.ids` is ~1.3 MB, and holding
/// it in memory just to find one name left that much heap resident for the app's lifetime.
pub fn pci_device_name_in<S: AsRef<str>>(lines: impl Iterator<Item = S>, vendor: &str, device: &str) -> Option<String> {
    let mut in_vendor = false;
    for l in lines {
        let l = l.as_ref();
        if l.starts_with('#') || l.is_empty() { continue; }
        if !l.starts_with('\t') {
            if in_vendor { return None; } // walked past our vendor block
            in_vendor = l.get(..4).is_some_and(|v| v.eq_ignore_ascii_case(vendor)) && l.get(4..6) == Some("  ");
        } else if in_vendor && !l.starts_with("\t\t") {
            let t = &l[1..];
            if t.get(..4).is_some_and(|d| d.eq_ignore_ascii_case(device)) {
                return t.get(6..).map(|s| s.trim().to_string());
            }
        }
    }
    None
}

/// "Navi 23 [Radeon RX 6600/6600 XT/6600M]" -> "Radeon RX 6600/6600 XT/6600M".
fn marketing_name(raw: &str) -> String {
    match (raw.rfind('['), raw.rfind(']')) {
        (Some(a), Some(b)) if b > a => raw[a + 1..b].to_string(),
        _ => raw.to_string(),
    }
}

fn read_trim(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

/// Cards under a `/sys/class/drm`-shaped root that expose amdgpu utilisation.
pub fn discover(drm_root: &Path, pci_lookup: &dyn Fn(&str, &str) -> Option<String>) -> Vec<GpuInfo> {
    let Ok(rd) = fs::read_dir(drm_root) else { return vec![] };
    let mut v: Vec<GpuInfo> = rd
        .filter_map(|e| {
            let card = e.ok()?.file_name().to_str()?.to_string();
            let is_card = card.strip_prefix("card").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            if !is_card { return None; }
            let dev = drm_root.join(&card).join("device");
            if !dev.join("gpu_busy_percent").exists() { return None; }
            let vendor = read_trim(dev.join("vendor")).unwrap_or_default();
            let device = read_trim(dev.join("device")).unwrap_or_default();
            let (v4, d4) = (vendor.trim_start_matches("0x"), device.trim_start_matches("0x"));
            let model = pci_lookup(v4, d4).map(|n| marketing_name(&n)).unwrap_or_else(|| format!("GPU {device}"));
            let name = [vendor_short(&vendor), &model].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
            let driver = fs::read_link(dev.join("driver")).ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned())).unwrap_or_default();
            Some(GpuInfo { card, name, driver, device_dir: dev, nvidia_index: None })
        })
        .collect();
    v.sort_by(|a, b| a.card.cmp(&b.card));
    v
}

pub fn sample(g: &GpuInfo) -> GpuSample {
    if let Some(i) = g.nvidia_index { return nvidia::latest(i); }
    let d = &g.device_dir;
    let num = |f: &str| hwmon::read_value(d, f);
    let hw = hwmon::first_hwmon_in(&d.join("hwmon"));
    let hv = |f: &str| hw.as_ref().and_then(|h| hwmon::read_value(h, f));
    GpuSample {
        busy_percent: num("gpu_busy_percent"),
        vram_used: num("mem_info_vram_used").map(|v| v as u64),
        vram_total: num("mem_info_vram_total").map(|v| v as u64),
        gtt_used: num("mem_info_gtt_used").map(|v| v as u64),
        gtt_total: num("mem_info_gtt_total").map(|v| v as u64),
        temp_c: hv("temp1_input").map(|m| m / 1000.0),
        fan_rpm: hv("fan1_input"),
        fan_percent: None,
        // power1_average is in microwatts; some boards only expose power1_input.
        power_w: hv("power1_average").or_else(|| hv("power1_input")).map(|u| u / 1e6),
        sclk_mhz: hv("freq1_input").map(|hz| hz / 1e6),
        mclk_mhz: hv("freq2_input").map(|hz| hz / 1e6),
    }
}

/// NVIDIA support through a long-running `nvidia-smi --loop-ms` child.
///
/// NOT verified on real NVIDIA hardware (none was available during development): the CSV
/// parsing is unit-tested against nvidia-smi's documented output format only.
pub mod nvidia {
    use super::{GpuInfo, GpuSample};
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader},
        path::PathBuf,
        process::{Command, Stdio},
        sync::{Mutex, OnceLock},
    };

    static LATEST: OnceLock<Mutex<HashMap<u32, GpuSample>>> = OnceLock::new();

    fn store() -> &'static Mutex<HashMap<u32, GpuSample>> {
        LATEST.get_or_init(Default::default)
    }

    pub fn latest(index: u32) -> GpuSample {
        store().lock().map(|m| m.get(&index).cloned().unwrap_or_default()).unwrap_or_default()
    }

    /// "[N/A]" / "[Not Supported]" / empty -> None.
    fn num(f: &str) -> Option<f64> {
        f.trim().parse().ok()
    }

    /// One CSV line of: index, utilization.gpu, memory.used, memory.total, temperature.gpu,
    /// fan.speed, power.draw, clocks.gr, clocks.mem (units stripped; memory in MiB).
    pub fn parse_sample_line(line: &str) -> Option<(u32, GpuSample)> {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 9 { return None; }
        let mib = |v: Option<f64>| v.map(|m| (m * 1024.0 * 1024.0) as u64);
        Some((f[0].trim().parse().ok()?, GpuSample {
            busy_percent: num(f[1]),
            vram_used: mib(num(f[2])),
            vram_total: mib(num(f[3])),
            temp_c: num(f[4]),
            fan_percent: num(f[5]),
            power_w: num(f[6]),
            sclk_mhz: num(f[7]),
            mclk_mhz: num(f[8]),
            ..Default::default()
        }))
    }

    /// `index, name` lines.
    pub fn parse_names(text: &str) -> Vec<(u32, String)> {
        text.lines().filter_map(|l| {
            let (i, n) = l.split_once(',')?;
            Some((i.trim().parse().ok()?, n.trim().to_string()))
        }).filter(|(_, n)| !n.is_empty()).collect()
    }

    /// Find NVIDIA GPUs and start the background monitor. Empty if `nvidia-smi` is absent.
    pub fn discover() -> Vec<GpuInfo> {
        discover_with("nvidia-smi")
    }

    /// Like [`discover`] with an explicit command (tests point this at a stand-in script).
    pub fn discover_with(cmd: &str) -> Vec<GpuInfo> {
        let Ok(out) = Command::new(cmd).args(["--query-gpu=index,name", "--format=csv,noheader"])
            .stderr(Stdio::null()).output() else { return vec![] };
        if !out.status.success() { return vec![]; }
        let gpus = parse_names(&String::from_utf8_lossy(&out.stdout));
        if gpus.is_empty() { return vec![]; }
        start_monitor(cmd);
        gpus.into_iter().map(|(i, name)| GpuInfo {
            card: format!("nvidia{i}"), name: format!("NVIDIA {}", name.trim_start_matches("NVIDIA ")),
            driver: "nvidia".into(), device_dir: PathBuf::new(), nvidia_index: Some(i),
        }).collect()
    }

    fn start_monitor(cmd: &str) {
        let child = Command::new(cmd)
            .args(["--query-gpu=index,utilization.gpu,memory.used,memory.total,temperature.gpu,fan.speed,power.draw,clocks.gr,clocks.mem",
                   "--format=csv,noheader,nounits", "--loop-ms=1000"])
            .stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null()).spawn();
        let Ok(mut child) = child else { return };
        let Some(stdout) = child.stdout.take() else { return };
        // The thread owns the child: when the app exits, nvidia-smi gets a broken pipe and stops.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some((i, s)) = parse_sample_line(&line)
                    && let Ok(mut m) = store().lock() { m.insert(i, s); }
            }
            let _ = child.wait();
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_a_normal_line() {
            let (i, s) = parse_sample_line("0, 37, 1024, 8192, 52, 45, 120.50, 1800, 7000").unwrap();
            assert_eq!(i, 0);
            assert_eq!(s.busy_percent, Some(37.0));
            assert_eq!(s.vram_used, Some(1024 * 1024 * 1024));
            assert_eq!(s.vram_total, Some(8192 * 1024 * 1024));
            assert_eq!((s.temp_c, s.fan_percent, s.power_w), (Some(52.0), Some(45.0), Some(120.5)));
            assert_eq!((s.sclk_mhz, s.mclk_mhz, s.fan_rpm), (Some(1800.0), Some(7000.0), None));
        }

        #[test]
        fn unsupported_fields_become_none() {
            let (i, s) = parse_sample_line("1, 5, 100, 4096, 40, [N/A], [Not Supported], 300, 405").unwrap();
            assert_eq!((i, s.fan_percent, s.power_w, s.busy_percent), (1, None, None, Some(5.0)));
        }

        #[test]
        fn rejects_garbage() {
            assert!(parse_sample_line("").is_none());
            assert!(parse_sample_line("x, 1, 2, 3, 4, 5, 6, 7, 8").is_none());
            assert!(parse_sample_line("0, 1, 2").is_none());
        }

        #[test]
        fn names() {
            assert_eq!(parse_names("0, NVIDIA GeForce RTX 3080
1, Tesla T4
bad
"), vec![(0, "NVIDIA GeForce RTX 3080".into()), (1, "Tesla T4".into())]);
        }

        /// End to end through a stand-in `nvidia-smi` script that prints output in the documented
        /// CSV format: discovery, spawning the streaming child, the reader thread, the shared store
        /// and `gpu::sample`. This validates the plumbing, NOT the real tool's output (no NVIDIA
        /// hardware was available) — so the format fidelity rests on the documentation.
        #[test]
        fn plumbing_works_end_to_end_with_a_stand_in_nvidia_smi() {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("tm-fake-smi-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("nvidia-smi");
            std::fs::write(&script, r#"#!/bin/sh
case "$*" in
  *index,name*) echo "7, NVIDIA GeForce RTX 3080" ;;
  *loop-ms*) i=3; while [ $i -lt 100 ]; do echo "7, $i, 1024, 8192, 50, [N/A], 120.50, 1800, 7000"; i=$((i+7)); sleep 0.05; done ;;
esac
"#).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

            // Executing a file just written can fail transiently ("text file busy") when another test
            // thread forks while the file is still open; retry briefly rather than weaken the check.
            let mut gpus = discover_with(script.to_str().unwrap());
            for _ in 0..40 {
                if !gpus.is_empty() { break; }
                std::thread::sleep(std::time::Duration::from_millis(25));
                gpus = discover_with(script.to_str().unwrap());
            }
            assert_eq!(gpus.len(), 1);
            assert_eq!((gpus[0].card.as_str(), gpus[0].name.as_str(), gpus[0].nvidia_index), ("nvidia7", "NVIDIA GeForce RTX 3080", Some(7)));

            // the streaming child's first lines arrive asynchronously: poll briefly
            let mut sample = crate::gpu::sample(&gpus[0]);
            for _ in 0..60 {
                if sample.busy_percent.is_some() { break; }
                std::thread::sleep(std::time::Duration::from_millis(50));
                sample = crate::gpu::sample(&gpus[0]);
            }
            assert!(sample.busy_percent.is_some_and(|b| b >= 3.0), "{sample:?}");
            assert_eq!(sample.vram_total, Some(8192 * 1024 * 1024));
            assert_eq!((sample.temp_c, sample.power_w, sample.fan_percent), (Some(50.0), Some(120.5), None));
            std::fs::remove_file(&script).unwrap();
        }

        #[test]
        fn a_missing_or_failing_command_yields_no_gpus() {
            assert!(discover_with("/definitely/not/a/real/nvidia-smi").is_empty());
            assert!(discover_with("false").is_empty()); // exits non-zero
            assert!(discover_with("true").is_empty());  // exits 0 but prints no GPUs
        }

        #[test]
        fn absent_driver_yields_no_gpus() {
            // Where nvidia-smi isn't installed this must be empty, never an error.
            if std::process::Command::new("nvidia-smi").output().is_err() { assert!(discover().is_empty()); }
        }
    }
}

/// Look a device up in the system's `pci.ids`, streaming the file line by line.
pub fn lookup_system_pci_name(vendor: &str, device: &str) -> Option<String> {
    use std::io::{BufRead, BufReader};
    let file = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"].iter().find_map(|p| fs::File::open(p).ok())?;
    pci_device_name_in(BufReader::new(file).lines().map_while(Result::ok), vendor, device)
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDS: &str = "# comment\n1000  Broadcom\n\t0001  Something\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t73ff  Navi 23 [Radeon RX 6600/6600 XT/6600M]\n\t\t1002 0e3a  Sub-entry\n\t7400  Other\n8086  Intel Corporation\n\t73ff  Wrong vendor\n";

    #[test]
    fn looks_up_names_in_the_right_vendor_block() {
        assert_eq!(pci_device_name(IDS, "1002", "73ff").as_deref(), Some("Navi 23 [Radeon RX 6600/6600 XT/6600M]"));
        assert_eq!(pci_device_name(IDS, "8086", "73FF").as_deref(), Some("Wrong vendor"));
        assert_eq!(pci_device_name(IDS, "1002", "ffff"), None);
        assert_eq!(pci_device_name(IDS, "9999", "73ff"), None);
    }

    #[test]
    fn streaming_lookup_matches_the_in_memory_one_and_stops_early() {
        let mut pulled = 0;
        let lines = IDS.lines().inspect(|_| pulled += 1);
        assert_eq!(pci_device_name_in(lines, "1002", "73ff").as_deref(), Some("Navi 23 [Radeon RX 6600/6600 XT/6600M]"));
        assert!(pulled < IDS.lines().count(), "must not read past the match: pulled {pulled}");
        assert_eq!(pci_device_name_in(IDS.lines().map(String::from), "8086", "73FF").as_deref(), Some("Wrong vendor"));
    }

    #[test]
    fn the_system_lookup_finds_a_well_known_device_if_pci_ids_is_installed() {
        if std::path::Path::new("/usr/share/hwdata/pci.ids").exists() || std::path::Path::new("/usr/share/misc/pci.ids").exists() {
            assert!(lookup_system_pci_name("1002", "73ff").is_some_and(|n| n.contains("Navi 23")), "RX 6600 should resolve");
        }
    }

    #[test]
    fn marketing_name_strips_codename() {
        assert_eq!(marketing_name("Navi 23 [Radeon RX 6600/6600 XT/6600M]"), "Radeon RX 6600/6600 XT/6600M");
        assert_eq!(marketing_name("Plain Name"), "Plain Name");
    }

    #[test]
    fn discovers_and_samples_fake_card() {
        let root = std::env::temp_dir().join(format!("tm-drm-{}", std::process::id()));
        let dev = root.join("card0/device");
        fs::create_dir_all(dev.join("hwmon/hwmon3")).unwrap();
        for (f, v) in [("gpu_busy_percent", "37"), ("vendor", "0x1002"), ("device", "0x73ff"),
                       ("mem_info_vram_used", "1000"), ("mem_info_vram_total", "8000")] {
            fs::write(dev.join(f), format!("{v}\n")).unwrap();
        }
        for (f, v) in [("temp1_input", "52000"), ("power1_average", "25000000"), ("freq1_input", "1500000000"), ("fan1_input", "900")] {
            fs::write(dev.join("hwmon/hwmon3").join(f), format!("{v}\n")).unwrap();
        }
        fs::create_dir_all(root.join("card0-DP-1")).unwrap(); // connector dirs are ignored
        let g = discover(&root, &|v, d| pci_device_name(IDS, v, d));
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].name, "AMD Radeon RX 6600/6600 XT/6600M");
        let s = sample(&g[0]);
        assert_eq!((s.busy_percent, s.vram_used, s.vram_total), (Some(37.0), Some(1000), Some(8000)));
        assert_eq!((s.temp_c, s.power_w, s.sclk_mhz, s.fan_rpm), (Some(52.0), Some(25.0), Some(1500.0), Some(900.0)));
        assert_eq!(s.mclk_mhz, None);
        fs::remove_dir_all(&root).unwrap();
    }
}
