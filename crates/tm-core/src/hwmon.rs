//! hwmon helpers: sysfs temperature/fan/power readings.
use std::{fs, path::{Path, PathBuf}};

fn read_f64(p: impl AsRef<Path>) -> Option<f64> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// Temperature in °C from a `tempN_input` file (millidegrees).
pub fn read_temp_c(path: &Path) -> Option<f64> {
    read_f64(path).map(|m| m / 1000.0)
}

/// First hwmon directory whose `name` is in `names`, under a `/sys/class/hwmon`-shaped root.
pub fn find_chip(root: &Path, names: &[&str]) -> Option<PathBuf> {
    let mut chips: Vec<PathBuf> = fs::read_dir(root).ok()?.filter_map(|e| Some(e.ok()?.path())).collect();
    chips.sort();
    chips.into_iter().find(|c| {
        fs::read_to_string(c.join("name")).is_ok_and(|n| names.contains(&n.trim()))
    })
}

/// CPU package temperature: k10temp/zenpower (Tctl/Tdie) or coretemp (Package id 0).
pub fn cpu_temp_c(root: &Path) -> Option<f64> {
    let chip = find_chip(root, &["k10temp", "zenpower", "coretemp", "cpu_thermal"])?;
    // Prefer a labelled package/die sensor, else temp1.
    for i in 1..=8 {
        let label = fs::read_to_string(chip.join(format!("temp{i}_label"))).unwrap_or_default();
        if ["Tctl", "Tdie", "Package"].iter().any(|k| label.contains(k)) {
            if let Some(t) = read_temp_c(&chip.join(format!("temp{i}_input"))) { return Some(t); }
        }
    }
    read_temp_c(&chip.join("temp1_input"))
}

/// First `hwmon*` subdirectory of a device dir (e.g. a GPU's `device/hwmon`).
pub fn first_hwmon_in(dir: &Path) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir).ok()?.filter_map(|e| Some(e.ok()?.path())).collect();
    v.sort();
    v.into_iter().next()
}

pub fn read_value(dir: &Path, file: &str) -> Option<f64> {
    read_f64(dir.join(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_chip(root: &Path, id: &str, name: &str, files: &[(&str, &str)]) {
        let d = root.join(id);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("name"), format!("{name}\n")).unwrap();
        for (f, v) in files { fs::write(d.join(f), v).unwrap(); }
    }

    #[test]
    fn finds_cpu_temp_via_label() {
        let root = std::env::temp_dir().join(format!("tm-hwmon-{}", std::process::id()));
        fake_chip(&root, "hwmon0", "nvme", &[("temp1_input", "30000\n")]);
        fake_chip(&root, "hwmon2", "k10temp", &[("temp1_label", "Tctl\n"), ("temp1_input", "49125\n")]);
        assert_eq!(cpu_temp_c(&root), Some(49.125));
        assert_eq!(find_chip(&root, &["nvme"]).unwrap().file_name().unwrap(), "hwmon0");
        assert!(find_chip(&root, &["nonexistent"]).is_none());
        fs::remove_dir_all(&root).unwrap();
    }
}
