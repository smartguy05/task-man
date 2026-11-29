//! User settings, stored as a tiny `key=value` file in `$XDG_CONFIG_HOME/task-man/`.
use std::{fs, io, path::PathBuf};

/// The tabs, in navigation order (Settings sits separately at the bottom).
pub const TABS: [&str; 5] = ["Processes", "Performance", "Details", "Services", "Startup apps"];

/// Details columns hidden until the user turns them on (like Windows, which also starts lean).
/// Every visible column costs ~2 MB of memory and a share of the per-second repaint work.
pub const DEFAULT_HIDDEN: [&str; 3] = ["CPU time", "Threads", "Nice"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefreshRate {
    Paused,
    Low,
    Normal,
    High,
}

impl RefreshRate {
    pub const ALL: [RefreshRate; 4] = [RefreshRate::Paused, RefreshRate::Low, RefreshRate::Normal, RefreshRate::High];

    /// How often the process lists refresh; 0 = never (until you switch to them again).
    pub fn millis(self) -> u64 {
        match self { RefreshRate::Paused => 0, RefreshRate::Low => 4000, RefreshRate::Normal => 1000, RefreshRate::High => 500 }
    }
    pub fn label(self) -> &'static str {
        match self {
            RefreshRate::Paused => "Paused",
            RefreshRate::Low => "Low (every 4 seconds)",
            RefreshRate::Normal => "Normal (every second)",
            RefreshRate::High => "High (twice a second)",
        }
    }
    fn key(self) -> &'static str {
        match self { RefreshRate::Paused => "paused", RefreshRate::Low => "low", RefreshRate::Normal => "normal", RefreshRate::High => "high" }
    }
    fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.key() == k.trim().to_lowercase())
    }
    pub fn index(self) -> u32 {
        Self::ALL.iter().position(|r| *r == self).unwrap_or(2) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub refresh: RefreshRate,
    pub default_tab: String,
    pub width: i32,
    pub height: i32,
    /// Titles of Details columns the user hid.
    pub details_hidden: Vec<String>,
    /// Stop refreshing the process lists while the window isn't focused.
    pub pause_in_background: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { refresh: RefreshRate::Normal, default_tab: "Performance".into(), width: 1100, height: 720, details_hidden: DEFAULT_HIDDEN.iter().map(|c| c.to_string()).collect(), pause_in_background: true }
    }
}

pub fn tab_index(name: &str) -> Option<usize> {
    TABS.iter().position(|t| t.to_lowercase().starts_with(&name.to_lowercase()))
}

impl Settings {
    /// Lenient: unknown keys and bad values fall back to defaults, never an error.
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for l in text.lines() {
            let Some((k, v)) = l.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "refresh" => if let Some(r) = RefreshRate::from_key(v) { s.refresh = r },
                "default_tab" => if let Some(i) = tab_index(v) { s.default_tab = TABS[i].to_string() },
                "width" => if let Ok(w) = v.parse::<i32>() { s.width = w.clamp(500, 10000) },
                "height" => if let Ok(h) = v.parse::<i32>() { s.height = h.clamp(400, 10000) },
                "pause_in_background" => s.pause_in_background = !matches!(v.to_lowercase().as_str(), "false" | "0" | "no" | "off"),
                "details_hidden" => s.details_hidden = v.split(',').map(str::trim).filter(|c| !c.is_empty()).map(String::from).collect(),
                _ => {}
            }
        }
        s
    }

    pub fn render(&self) -> String {
        format!("refresh={}\ndefault_tab={}\nwidth={}\nheight={}\ndetails_hidden={}\npause_in_background={}\n",
            self.refresh.key(), self.default_tab, self.width, self.height, self.details_hidden.join(","), self.pause_in_background)
    }

    pub fn path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))).unwrap_or_default();
        base.join("task-man").join("settings.conf")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() { fs::create_dir_all(dir)?; }
        let tmp = path.with_extension("conf.tmp");
        fs::write(&tmp, self.render())?;
        fs::rename(tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_roundtrip() {
        let d = Settings::default();
        assert_eq!(Settings::parse(&d.render()), d);
        let s = Settings { refresh: RefreshRate::High, default_tab: "Details".into(), width: 900, height: 600, details_hidden: vec!["GPU".into(), "Nice".into()], pause_in_background: false };
        assert_eq!(Settings::parse(&s.render()), s);
    }

    #[test]
    fn parsing_is_lenient() {
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(Settings::parse("garbage\n=\nrefresh=turbo\ndefault_tab=nowhere\nwidth=abc\nunknown=1\n"), Settings::default());
        let s = Settings::parse("refresh=PAUSED\ndefault_tab=serv\nwidth=99999\nheight=1\n");
        assert_eq!((s.refresh, s.default_tab.as_str(), s.width, s.height), (RefreshRate::Paused, "Services", 10000, 400));
    }

    #[test]
    fn leaner_columns_by_default_but_an_explicit_choice_wins() {
        // nothing saved yet -> the lean default
        assert_eq!(Settings::parse("refresh=normal\n").details_hidden, ["CPU time", "Threads", "Nice"]);
        // the user turned everything on (the key is written, empty) -> keep it that way
        assert!(Settings::parse("details_hidden=\n").details_hidden.is_empty());
        // and a saved choice round-trips exactly
        let s = Settings { details_hidden: vec!["GPU".into()], ..Default::default() };
        assert_eq!(Settings::parse(&s.render()).details_hidden, ["GPU"]);
    }

    #[test]
    fn pausing_in_the_background_is_on_by_default_and_can_be_turned_off() {
        assert!(Settings::default().pause_in_background);
        assert!(Settings::parse("").pause_in_background);
        for off in ["false", "FALSE", "0", "no", "off"] { assert!(!Settings::parse(&format!("pause_in_background={off}\n")).pause_in_background, "{off}"); }
        assert!(Settings::parse("pause_in_background=true\n").pause_in_background);
        assert!(Settings::parse("pause_in_background=banana\n").pause_in_background, "unknown values keep the default");
        let s = Settings { pause_in_background: false, ..Default::default() };
        assert!(!Settings::parse(&s.render()).pause_in_background);
    }

    #[test]
    fn hidden_columns_parse() {
        assert_eq!(Settings::parse("details_hidden=GPU, Nice,,Threads\n").details_hidden, ["GPU", "Nice", "Threads"]);
        assert!(Settings::parse("details_hidden=\n").details_hidden.is_empty());
    }

    #[test]
    fn refresh_rates() {
        assert_eq!(RefreshRate::ALL.map(|r| r.millis()), [0, 4000, 1000, 500]);
        for r in RefreshRate::ALL { assert_eq!(RefreshRate::ALL[r.index() as usize], r); }
    }

    #[test]
    fn tab_lookup_by_prefix() {
        assert_eq!(tab_index("perf"), Some(1));
        assert_eq!(tab_index("Startup"), Some(4));
        assert_eq!(tab_index("settings"), None);
    }
}
