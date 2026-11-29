//! XDG autostart entries: list them and enable/disable via user-level overrides.
//!
//! User entries (`$XDG_CONFIG_HOME/autostart`) override system ones
//! (`$XDG_CONFIG_DIRS/autostart`) of the same file name. We never modify system
//! files: disabling a system entry writes a user override.
use std::{collections::{BTreeMap, HashMap}, fs, io, path::{Path, PathBuf}};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    User,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupEntry {
    /// File name, e.g. `pia-client.desktop` (the identity of the entry).
    pub file: String,
    pub name: String,
    pub exec: String,
    pub comment: String,
    pub icon: Option<String>,
    pub enabled: bool,
    pub source: Source,
}

/// Key/value pairs of the `[Desktop Entry]` group (unlocalised keys only).
pub fn parse_desktop(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    let mut in_entry = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') { in_entry = l == "[Desktop Entry]"; continue; }
        if !in_entry || l.starts_with('#') { continue; }
        if let Some((k, v)) = l.split_once('=') {
            if !k.contains('[') { m.entry(k.trim().to_string()).or_insert_with(|| v.trim().to_string()); }
        }
    }
    m
}

fn truthy(v: Option<&String>) -> bool {
    v.is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
}

/// Does `OnlyShowIn`/`NotShowIn` allow this entry on the current desktop(s)?
pub fn applies_to_desktop(kv: &HashMap<String, String>, desktops: &[&str]) -> bool {
    let has = |key: &str| kv.get(key).map(|v| v.split(';').filter(|s| !s.is_empty()).any(|d| desktops.iter().any(|c| c.eq_ignore_ascii_case(d))));
    match (has("OnlyShowIn"), has("NotShowIn")) {
        (Some(only), _) if !only => false,
        (_, Some(not)) if not => false,
        _ => true,
    }
}

fn is_enabled(kv: &HashMap<String, String>) -> bool {
    !truthy(kv.get("Hidden")) && kv.get("X-GNOME-Autostart-enabled").map_or(true, |v| !v.eq_ignore_ascii_case("false"))
}

fn desktop_files(dir: &Path) -> Vec<(String, PathBuf)> {
    fs::read_dir(dir).into_iter().flatten().filter_map(|e| {
        let e = e.ok()?;
        let n = e.file_name().to_str()?.to_string();
        n.ends_with(".desktop").then(|| (n, e.path()))
    }).collect()
}

/// Entries that would actually start in this desktop (enabled or not), sorted by name.
pub fn list(user_dir: &Path, system_dirs: &[PathBuf], desktops: &[&str]) -> Vec<StartupEntry> {
    // file name -> (effective path, is a system file also present)
    let mut files: BTreeMap<String, (PathBuf, bool)> = BTreeMap::new();
    for d in system_dirs.iter().rev() { // earlier XDG_CONFIG_DIRS entries have priority
        for (n, p) in desktop_files(d) { files.insert(n, (p, true)); }
    }
    for (n, p) in desktop_files(user_dir) {
        let in_system = files.contains_key(&n);
        files.insert(n, (p, in_system));
    }
    let mut out: Vec<StartupEntry> = files.into_iter().filter_map(|(file, (path, in_system))| {
        let kv = parse_desktop(&fs::read_to_string(path).ok()?);
        if kv.get("Type").is_some_and(|t| t != "Application") || !applies_to_desktop(&kv, desktops) { return None; }
        let exec = kv.get("Exec")?.clone();
        Some(StartupEntry {
            name: kv.get("Name").cloned().unwrap_or_else(|| file.trim_end_matches(".desktop").to_string()),
            comment: kv.get("Comment").cloned().unwrap_or_default(),
            icon: kv.get("Icon").cloned(),
            enabled: is_enabled(&kv),
            source: if in_system { Source::System } else { Source::User },
            exec, file,
        })
    }).collect();
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

/// Set (`Some`) or remove (`None`) a key inside `[Desktop Entry]`, keeping everything else.
pub fn set_key(text: &str, key: &str, value: Option<&str>) -> String {
    let mut out: Vec<String> = Vec::new();
    let (mut in_entry, mut done, mut last_entry_line) = (false, false, None);
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            if in_entry && !done { if let Some(v) = value { out.insert(last_entry_line.map_or(out.len(), |i: usize| i + 1), format!("{key}={v}")); done = true; } }
            in_entry = t == "[Desktop Entry]";
        } else if in_entry && t.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            if let (Some(v), false) = (value, done) { out.push(format!("{key}={v}")); done = true; }
            continue; // drop the old line (and any duplicates)
        }
        if in_entry && !t.is_empty() { last_entry_line = Some(out.len()); }
        out.push(l.to_string());
    }
    if in_entry && !done { if let Some(v) = value { out.insert(last_entry_line.map_or(out.len(), |i| i + 1), format!("{key}={v}")); } }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Enable/disable an entry by writing a user-level file (copying the system one first if needed).
pub fn set_enabled(user_dir: &Path, system_dirs: &[PathBuf], file: &str, enabled: bool) -> io::Result<()> {
    if file.contains('/') || !file.ends_with(".desktop") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid autostart file name"));
    }
    let user_path = user_dir.join(file);
    let original = match fs::read_to_string(&user_path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => system_dirs.iter().find_map(|d| fs::read_to_string(d.join(file)).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{file} not found")))?,
        Err(e) => return Err(e),
    };
    let text = set_key(&original, "Hidden", None);
    let text = set_key(&text, "X-GNOME-Autostart-enabled", Some(if enabled { "true" } else { "false" }));
    fs::create_dir_all(user_dir)?;
    let tmp = user_dir.join(format!(".{file}.tmp"));
    fs::write(&tmp, text)?;
    fs::rename(tmp, user_path)
}

pub fn default_dirs() -> (PathBuf, Vec<PathBuf>) {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let cfg = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    let dirs = std::env::var("XDG_CONFIG_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/etc/xdg".into());
    (cfg.join("autostart"), dirs.split(':').map(|d| Path::new(d).join("autostart")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tm-auto-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    const SYS: &str = "[Desktop Entry]\nType=Application\nName=Sys App\nName[de]=Sys-App\nExec=/usr/bin/sys-app --flag\nIcon=sys-icon\nX-Other=1\n\n[Desktop Action x]\nName=Other\n";

    #[test]
    fn parses_only_the_entry_group_unlocalised() {
        let kv = parse_desktop(SYS);
        assert_eq!(kv["Name"], "Sys App");
        assert_eq!(kv["Exec"], "/usr/bin/sys-app --flag");
        assert!(!kv.contains_key("Name[de]"));
    }

    #[test]
    fn desktop_filters() {
        let kv = |s: &str| parse_desktop(&format!("[Desktop Entry]\n{s}\n"));
        let d = ["ubuntu", "GNOME"];
        assert!(applies_to_desktop(&kv("Name=x"), &d));
        assert!(applies_to_desktop(&kv("OnlyShowIn=GNOME;KDE;"), &d));
        assert!(!applies_to_desktop(&kv("OnlyShowIn=KDE;"), &d));
        assert!(!applies_to_desktop(&kv("NotShowIn=GNOME;"), &d));
        assert!(applies_to_desktop(&kv("NotShowIn=KDE;"), &d));
    }

    #[test]
    fn set_key_edits_in_place() {
        let t = set_key(SYS, "X-GNOME-Autostart-enabled", Some("false"));
        assert!(t.contains("X-GNOME-Autostart-enabled=false\n"));
        assert!(t.contains("[Desktop Action x]\nName=Other")); // other groups untouched
        // the key was inserted inside [Desktop Entry], before the next group
        assert!(t.find("X-GNOME-Autostart-enabled").unwrap() < t.find("[Desktop Action x]").unwrap());
        // replacing doesn't duplicate; removing works
        let t2 = set_key(&t, "X-GNOME-Autostart-enabled", Some("true"));
        assert_eq!(t2.matches("X-GNOME-Autostart-enabled").count(), 1);
        assert!(!set_key(&t2, "X-GNOME-Autostart-enabled", None).contains("X-GNOME-Autostart-enabled"));
    }

    #[test]
    fn user_overrides_system_and_disable_writes_override() {
        let (root, user, sys) = (tmp("a"), tmp("a").join("user"), tmp("a").join("sys"));
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(&sys).unwrap();
        fs::write(sys.join("sys-app.desktop"), SYS).unwrap();
        fs::write(sys.join("other.desktop"), "[Desktop Entry]\nType=Application\nName=Other\nExec=o\nOnlyShowIn=KDE;\n").unwrap();
        fs::write(user.join("mine.desktop"), "[Desktop Entry]\nType=Application\nName=Mine\nExec=mine\nIcon=m\n").unwrap();
        let d = ["GNOME"];
        let sysv = vec![sys.clone()];

        let l = list(&user, &sysv, &d);
        assert_eq!(l.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Mine", "Sys App"]); // KDE-only one hidden
        assert!(l.iter().all(|e| e.enabled));
        assert_eq!(l.iter().find(|e| e.file == "mine.desktop").unwrap().source, Source::User);
        assert_eq!(l.iter().find(|e| e.file == "sys-app.desktop").unwrap().source, Source::System);

        set_enabled(&user, &sysv, "sys-app.desktop", false).unwrap();
        assert_eq!(fs::read_to_string(sys.join("sys-app.desktop")).unwrap(), SYS, "system file must be untouched");
        let l = list(&user, &sysv, &d);
        let e = l.iter().find(|e| e.file == "sys-app.desktop").unwrap();
        assert!(!e.enabled);
        assert_eq!(e.source, Source::System, "still a system entry, just overridden");

        set_enabled(&user, &sysv, "sys-app.desktop", true).unwrap();
        assert!(list(&user, &sysv, &d).iter().find(|e| e.file == "sys-app.desktop").unwrap().enabled);

        set_enabled(&user, &sysv, "mine.desktop", false).unwrap();
        assert!(!list(&user, &sysv, &d).iter().find(|e| e.file == "mine.desktop").unwrap().enabled);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hidden_counts_as_disabled_and_enabling_clears_it() {
        let (user, sys) = (tmp("b").join("user"), tmp("b").join("sys"));
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(&sys).unwrap();
        fs::write(user.join("h.desktop"), "[Desktop Entry]\nType=Application\nName=H\nExec=h\nHidden=true\n").unwrap();
        assert!(!list(&user, &[], &["GNOME"])[0].enabled);
        set_enabled(&user, &[], "h.desktop", true).unwrap();
        assert!(list(&user, &[], &["GNOME"])[0].enabled);
        assert!(!fs::read_to_string(user.join("h.desktop")).unwrap().contains("Hidden"));
        fs::remove_dir_all(user.parent().unwrap()).unwrap();
    }

    #[test]
    fn rejects_path_traversal_and_missing() {
        let u = tmp("c");
        assert!(set_enabled(&u, &[], "../evil.desktop", false).is_err());
        assert!(set_enabled(&u, &[], "notdesktop", false).is_err());
        assert!(set_enabled(&u, &[], "ghost.desktop", false).is_err());
        fs::remove_dir_all(u).unwrap();
    }

    #[test]
    fn live_listing_does_not_panic() {
        let (u, s) = default_dirs();
        let _ = list(&u, &s, &["GNOME"]);
    }
}
