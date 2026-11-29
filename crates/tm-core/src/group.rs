//! Classify a process by its cgroup into Task-Manager-style sections:
//! Apps / Background processes / System processes, plus a group key
//! (one app or one systemd unit) used to nest processes under a parent row.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Section {
    Apps = 0,
    Background = 1,
    System = 2,
}

impl Section {
    pub const ALL: [Section; 3] = [Section::Apps, Section::Background, Section::System];
    pub fn title(self) -> &'static str {
        match self {
            Section::Apps => "Apps",
            Section::Background => "Background processes",
            Section::System => "System processes",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub section: Section,
    /// Unique within a section; processes sharing a key are grouped.
    pub key: String,
    /// Fallback display name (an app id for apps, a unit name otherwise).
    pub label: String,
    /// Desktop application id for `Section::Apps` (e.g. "google-chrome").
    pub app_id: Option<String>,
}

/// Decode systemd's `\xNN` unit-name escapes (e.g. `\x2d` -> `-`).
pub fn unescape(s: &str) -> String {
    let mut parts = s.split("\\x");
    let mut out = parts.next().unwrap_or("").to_string();
    for p in parts {
        match p.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) => {
                out.push(b as char);
                out.push_str(&p[2..]);
            }
            None => {
                out.push_str("\\x");
                out.push_str(p);
            }
        }
    }
    out
}

fn strip_unit_ext(unit: &str) -> &str {
    match unit.rsplit_once('.') {
        Some((base, "service" | "scope" | "slice" | "socket" | "mount" | "timer")) => base,
        _ => unit,
    }
}

/// Desktop app id from a unit directly under `app.slice`, if it is an app.
///
/// `app-gnome-google\x2dchrome-123.scope` -> `google-chrome`;
/// `app-com.anthropic.Claude-9.scope` -> `com.anthropic.Claude`;
/// `app-org.gnome.Terminal.slice` -> `org.gnome.Terminal`;
/// `snap.discord.discord-<uuid>.scope` -> `discord`.
fn app_id_from_unit(unit: &str) -> Option<String> {
    if let Some(rest) = unit.strip_prefix("app-") {
        let mut tokens: Vec<&str> = strip_unit_ext(rest).split('-').collect();
        if tokens.len() > 1 && tokens.last().is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())) {
            tokens.pop(); // instance id
        }
        if tokens.len() > 1 {
            tokens.remove(0); // launcher (gnome, kde, flatpak, ...)
        }
        let id = tokens.iter().map(|t| unescape(t)).collect::<Vec<_>>().join("-");
        return (!id.is_empty()).then_some(id);
    }
    if let (Some(rest), true) = (unit.strip_prefix("snap."), unit.ends_with(".scope")) {
        return rest.split('.').next().filter(|s| !s.is_empty()).map(unescape);
    }
    None
}

/// Friendly label for a unit: `docker-<64 hex>.scope` -> `Docker container 92a9fe33b9e0`.
fn unit_label(unit: &str) -> String {
    let base = unescape(strip_unit_ext(unit));
    // `system-cups.slice` is the slice for the cups services, not a thing called "system-cups".
    if unit.ends_with(".slice") {
        if let Some(rest) = base.strip_prefix("system-").filter(|r| !r.is_empty()) { return rest.to_string(); }
    }
    if let Some(id) = base.strip_prefix("docker-") {
        if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("Docker container {}", &id[..12]);
        }
    }
    base
}

fn unit_class(section: Section, unit: &str) -> Classification {
    Classification { section, key: unit.to_string(), label: unit_label(unit), app_id: None }
}

/// Classify a cgroup v2 path (as in `/proc/[pid]/cgroup`, the `0::` line).
pub fn classify(cgroup: &str, my_uid: u32) -> Classification {
    let segs: Vec<&str> = cgroup.split('/').filter(|s| !s.is_empty()).collect();
    let Some(&first) = segs.first() else {
        return Classification { section: Section::System, key: "kernel".into(), label: "Kernel threads".into(), app_id: None };
    };
    let user_slice = format!("user-{my_uid}.slice");
    let user_unit = format!("user@{my_uid}.service");

    if first == "user.slice" && segs.get(1).is_some_and(|s| *s == user_slice) {
        return match segs.get(2) {
            Some(u) if *u == user_unit => match segs.get(3) {
                Some(&"app.slice") => match segs.get(4) {
                    Some(unit) => match app_id_from_unit(unit) {
                        Some(id) => Classification {
                            section: Section::Apps,
                            key: format!("app:{id}"),
                            label: id.clone(),
                            app_id: Some(id),
                        },
                        None => unit_class(Section::Background, unit),
                    },
                    None => unit_class(Section::Background, "app.slice"),
                },
                // session.slice/<service>, init.scope, ...: use the innermost unit.
                Some(unit) => unit_class(Section::Background, segs.get(4).unwrap_or(unit)),
                None => unit_class(Section::Background, &user_unit),
            },
            Some(unit) => unit_class(Section::Background, unit), // session-N.scope etc.
            None => unit_class(Section::Background, &user_slice),
        };
    }
    let unit = if first == "system.slice" { segs.get(1).copied().unwrap_or(first) } else { segs.last().copied().unwrap_or(first) };
    unit_class(Section::System, unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    const U: &str = "/user.slice/user-1000.slice/user@1000.service";

    fn c(path: &str) -> Classification { classify(path, 1000) }

    #[test]
    fn gnome_launched_app_with_escaped_dash() {
        let r = c(&format!("{U}/app.slice/app-gnome-google\\x2dchrome-12345.scope"));
        assert_eq!(r.section, Section::Apps);
        assert_eq!(r.app_id.as_deref(), Some("google-chrome"));
        assert_eq!(r.key, "app:google-chrome");
    }

    #[test]
    fn reverse_dns_app_and_launcher_less_scope() {
        assert_eq!(c(&format!("{U}/app.slice/app-com.anthropic.Claude-777.scope")).app_id.as_deref(), Some("com.anthropic.Claude"));
        assert_eq!(c(&format!("{U}/app.slice/app-gnome-com.anthropic.Claude-8.scope")).app_id.as_deref(), Some("com.anthropic.Claude"));
        assert_eq!(c(&format!("{U}/app.slice/app-gnome-nemo-42.scope")).app_id.as_deref(), Some("nemo"));
    }

    #[test]
    fn app_slice_groups_children_under_one_app() {
        let a = c(&format!("{U}/app.slice/app-org.gnome.Terminal.slice/vte-spawn-275c.scope"));
        let b = c(&format!("{U}/app.slice/app-org.gnome.Terminal.slice/gnome-terminal-server.service"));
        assert_eq!(a.section, Section::Apps);
        assert_eq!(a, b);
        assert_eq!(a.app_id.as_deref(), Some("org.gnome.Terminal"));
    }

    #[test]
    fn snap_scopes_are_apps_snap_services_are_background() {
        assert_eq!(c(&format!("{U}/app.slice/snap.discord.discord-d6332194-be38.scope")).app_id.as_deref(), Some("discord"));
        assert_eq!(c(&format!("{U}/app.slice/snap.sublime-text.subl-cc56.scope")).app_id.as_deref(), Some("sublime-text"));
        let s = c(&format!("{U}/app.slice/snap.snapd-desktop-integration.snapd-desktop-integration.service"));
        assert_eq!(s.section, Section::Background);
    }

    #[test]
    fn session_services_are_background() {
        let r = c(&format!("{U}/session.slice/gvfs-daemon.service"));
        assert_eq!((r.section, r.key.as_str(), r.label.as_str()), (Section::Background, "gvfs-daemon.service", "gvfs-daemon"));
        assert_eq!(c(&format!("{U}/init.scope")).section, Section::Background);
        assert_eq!(c(&format!("{U}/app.slice/gcr-ssh-agent.service")).section, Section::Background);
        assert_eq!(c("/user.slice/user-1000.slice/session-2.scope").section, Section::Background);
    }

    #[test]
    fn system_and_kernel() {
        let d = c("/system.slice/docker.service");
        assert_eq!((d.section, d.label.as_str()), (Section::System, "docker"));
        assert_eq!(c("/").key, "kernel");
        assert_eq!(c("").section, Section::System);
        assert_eq!(c("/init.scope").section, Section::System);
    }

    #[test]
    fn docker_container_scopes_get_short_labels() {
        let id = "92a9fe33b9e0b8adc969cb3623883ea54fde2574498e89d951ffa3500616abf9";
        let r = c(&format!("/system.slice/docker-{id}.scope"));
        assert_eq!(r.label, "Docker container 92a9fe33b9e0");
        assert!(r.key.contains(id)); // key stays unique
    }

    #[test]
    fn slice_labels_drop_the_system_prefix() {
        let r = c("/system.slice/system-cups.slice/cups.service");
        assert_eq!((r.section, r.label.as_str()), (Section::System, "cups"));
        assert_eq!(c("/system.slice/system-getty.slice/getty@tty1.service").label, "getty");
        // a plain service that merely starts with "system-" keeps its name
        assert_eq!(c("/system.slice/system-foo.service").label, "system-foo");
    }

    #[test]
    fn other_users_are_system() {
        let r = classify("/user.slice/user-1001.slice/user@1001.service/app.slice/app-gnome-foo-1.scope", 1000);
        assert_eq!(r.section, Section::System);
    }

    #[test]
    fn unescape_handles_malformed() {
        assert_eq!(unescape("a\\x2db"), "a-b");
        assert_eq!(unescape("a\\xZZb"), "a\\xZZb");
        assert_eq!(unescape("plain"), "plain");
    }
}
