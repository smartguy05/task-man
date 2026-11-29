//! systemd service listing and control over D-Bus (system or per-user manager).
use std::collections::HashMap;
use zbus::{blocking::{Connection, Proxy}, proxy::MethodFlags, zvariant::OwnedObjectPath};

const DEST: &str = "org.freedesktop.systemd1";
const PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const SERVICE: &str = "org.freedesktop.systemd1.Service";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bus {
    System,
    Session,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unit {
    pub name: String,
    pub description: String,
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    /// Main PID (0 when not running).
    pub main_pid: u32,
    /// enabled / disabled / static / masked ... ("" when unknown).
    pub startup: String,
}

impl Unit {
    pub fn is_running(&self) -> bool {
        self.active_state == "active" || self.active_state == "activating" || self.active_state == "reloading"
    }
    /// Task-Manager-style status word.
    pub fn status(&self) -> &'static str {
        match self.active_state.as_str() {
            // A oneshot that finished but stays "active" (RemainAfterExit).
            "active" if self.sub_state == "exited" => "Exited",
            "active" | "reloading" => "Running",
            "activating" => "Starting",
            "deactivating" => "Stopping",
            "failed" => "Failed",
            _ => "Stopped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    fn method(self) -> &'static str {
        match self { Action::Start => "StartUnit", Action::Stop => "StopUnit", Action::Restart => "RestartUnit" }
    }
}

type ListedUnit = (String, String, String, String, String, String, OwnedObjectPath, u32, String, OwnedObjectPath);

pub struct Systemd {
    conn: Connection,
}

impl Systemd {
    pub fn connect(bus: Bus) -> zbus::Result<Self> {
        Ok(Self { conn: match bus { Bus::System => Connection::system()?, Bus::Session => Connection::session()? } })
    }

    fn manager(&self) -> zbus::Result<Proxy<'_>> {
        Proxy::new(&self.conn, DEST, PATH, MANAGER)
    }

    /// All loaded `.service` units, with main PID and startup type filled in.
    pub fn list_services(&self) -> zbus::Result<Vec<Unit>> {
        let m = self.manager()?;
        let listed: Vec<ListedUnit> = m.call("ListUnits", &())?;
        let files: Vec<(String, String)> = m.call("ListUnitFiles", &()).unwrap_or_default();
        let startup: HashMap<&str, &str> = files.iter()
            .filter_map(|(p, s)| Some((p.rsplit('/').next()?, s.as_str()))).collect();

        let mut out = Vec::new();
        for (name, description, load_state, active_state, sub_state, _, path, ..) in &listed {
            if !name.ends_with(".service") || load_state == "not-found" { continue; }
            let mut u = Unit {
                name: name.clone(), description: description.clone(), load_state: load_state.clone(),
                active_state: active_state.clone(), sub_state: sub_state.clone(),
                startup: startup.get(name.as_str()).copied().unwrap_or("").to_string(), main_pid: 0,
            };
            if u.is_running() {
                // A unit vanishing between the two calls is not an error.
                u.main_pid = Proxy::new(&self.conn, DEST, path.as_str(), SERVICE)
                    .and_then(|p| p.get_property::<u32>("MainPID")).unwrap_or(0);
            }
            out.push(u);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Start/stop/restart. Sets "allow interactive authorization" so polkit can prompt.
    pub fn act(&self, name: &str, action: Action) -> zbus::Result<()> {
        let _job: OwnedObjectPath = self.manager()?
            .call_with_flags(action.method(), MethodFlags::AllowInteractiveAuth.into(), &(name, "replace"))?
            .ok_or_else(|| zbus::Error::Failure("no reply from systemd".into()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_words() {
        let u = |s: &str| Unit { active_state: s.into(), ..Default::default() };
        assert_eq!(u("active").status(), "Running");
        let done = Unit { active_state: "active".into(), sub_state: "exited".into(), ..Default::default() };
        assert_eq!(done.status(), "Exited");
        assert!(done.is_running()); // can still be stopped
        assert_eq!(u("failed").status(), "Failed");
        assert_eq!(u("inactive").status(), "Stopped");
        assert_eq!(u("activating").status(), "Starting");
        assert!(u("active").is_running() && !u("inactive").is_running());
    }

    #[test]
    fn live_system_services_listed() {
        // Skipped (not failed) where no system bus is reachable, e.g. minimal containers.
        let Ok(sd) = Systemd::connect(Bus::System) else { return };
        let units = sd.list_services().expect("ListUnits");
        assert!(units.iter().all(|u| u.name.ends_with(".service")));
        let dbus = units.iter().find(|u| u.name == "dbus.service").expect("dbus.service");
        assert!(dbus.is_running() && dbus.main_pid > 0, "{dbus:?}");
    }

    #[test]
    fn live_user_manager_reachable() {
        let Ok(sd) = Systemd::connect(Bus::Session) else { return };
        assert!(!sd.list_services().unwrap().is_empty());
    }
}
