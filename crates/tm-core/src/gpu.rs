//! GPU discovery and sampling via DRM/amdgpu sysfs. (NVIDIA/Intel: not yet supported.)
use crate::hwmon;
use std::{fs, path::{Path, PathBuf}};

#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub card: String,
    pub name: String,
    pub driver: String,
    pub device_dir: PathBuf,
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
    pub power_w: Option<f64>,
    pub sclk_mhz: Option<f64>,
    pub mclk_mhz: Option<f64>,
}

fn vendor_short(id: &str) -> &'static str {
    match id { "0x1002" => "AMD", "0x10de" => "NVIDIA", "0x8086" => "Intel", _ => "" }
}

/// Look up a PCI device name in `pci.ids` text. `vendor`/`device` are 4 hex digits, no prefix.
pub fn pci_device_name(ids: &str, vendor: &str, device: &str) -> Option<String> {
    let mut in_vendor = false;
    for l in ids.lines() {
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
pub fn discover(drm_root: &Path, pci_ids: &str) -> Vec<GpuInfo> {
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
            let model = pci_device_name(pci_ids, v4, d4).map(|n| marketing_name(&n)).unwrap_or_else(|| format!("GPU {device}"));
            let name = [vendor_short(&vendor), &model].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
            let driver = fs::read_link(dev.join("driver")).ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned())).unwrap_or_default();
            Some(GpuInfo { card, name, driver, device_dir: dev })
        })
        .collect();
    v.sort_by(|a, b| a.card.cmp(&b.card));
    v
}

pub fn sample(g: &GpuInfo) -> GpuSample {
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
        // power1_average is in microwatts; some boards only expose power1_input.
        power_w: hv("power1_average").or_else(|| hv("power1_input")).map(|u| u / 1e6),
        sclk_mhz: hv("freq1_input").map(|hz| hz / 1e6),
        mclk_mhz: hv("freq2_input").map(|hz| hz / 1e6),
    }
}

pub fn load_pci_ids() -> String {
    ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"]
        .iter().find_map(|p| fs::read_to_string(p).ok()).unwrap_or_default()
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
        let g = discover(&root, IDS);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].name, "AMD Radeon RX 6600/6600 XT/6600M");
        let s = sample(&g[0]);
        assert_eq!((s.busy_percent, s.vram_used, s.vram_total), (Some(37.0), Some(1000), Some(8000)));
        assert_eq!((s.temp_c, s.power_w, s.sclk_mhz, s.fan_rpm), (Some(52.0), Some(25.0), Some(1500.0), Some(900.0)));
        assert_eq!(s.mclk_mhz, None);
        fs::remove_dir_all(&root).unwrap();
    }
}
