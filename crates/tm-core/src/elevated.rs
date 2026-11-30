//! Client for the privileged helper (`task-man-helper`), used when a process
//! operation is refused for lack of permission. The helper asks polkit, so the
//! desktop shows its usual authentication dialog.
use crate::actions::Op;
use zbus::{blocking::{Connection, Proxy}, proxy::MethodFlags};

pub const BUS_NAME: &str = "io.github.smartguy05.TaskMan.Helper";
pub const OBJECT_PATH: &str = "/io/github/smartguy05/TaskMan/Helper";
pub const INTERFACE: &str = "io.github.smartguy05.TaskMan.Helper1";
/// The polkit action the helper checks before doing anything.
pub const POLKIT_ACTION: &str = "io.github.smartguy05.TaskMan.manage-process";

#[derive(Debug, PartialEq, Eq)]
pub enum ElevatedError {
    /// The helper isn't installed (or can't be started).
    Unavailable(String),
    /// Authentication was refused or cancelled.
    Denied(String),
    /// The helper ran but the operation itself failed (e.g. the process exited).
    Failed(String),
}

impl std::fmt::Display for ElevatedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ElevatedError::Unavailable(m) => write!(f, "The privileged helper isn't installed ({m})"),
            ElevatedError::Denied(m) => write!(f, "Not authorised: {m}"),
            ElevatedError::Failed(m) => write!(f, "{m}"),
        }
    }
}

fn classify(e: zbus::Error) -> ElevatedError {
    use zbus::fdo::Error as F;
    let msg = e.to_string();
    match e {
        zbus::Error::MethodError(name, desc, _) => match name.as_str() {
            "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound" | "org.freedesktop.DBus.Error.Spawn.ExecFailed"
            | "org.freedesktop.DBus.Error.Spawn.ChildExited" => ElevatedError::Unavailable(desc.unwrap_or(msg)),
            "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.DBus.Error.AuthFailed" => ElevatedError::Denied(desc.unwrap_or(msg)),
            _ => ElevatedError::Failed(desc.unwrap_or(msg)),
        },
        zbus::Error::FDO(f) => match *f {
            F::ServiceUnknown(m) | F::NameHasNoOwner(m) => ElevatedError::Unavailable(m),
            F::AccessDenied(m) | F::AuthFailed(m) => ElevatedError::Denied(m),
            other => ElevatedError::Failed(other.to_string()),
        },
        zbus::Error::InputOutput(_) | zbus::Error::Address(_) => ElevatedError::Unavailable(msg),
        _ => ElevatedError::Failed(msg),
    }
}

pub struct Elevated {
    conn: Connection,
    dest: String,
}

impl Elevated {
    /// The real helper on the system bus.
    pub fn system() -> Result<Self, ElevatedError> {
        Self::connect(Connection::system(), BUS_NAME)
    }

    /// Any bus/name (used by tests against an in-process helper).
    pub fn connect(conn: zbus::Result<Connection>, dest: &str) -> Result<Self, ElevatedError> {
        Ok(Self { conn: conn.map_err(classify)?, dest: dest.to_string() })
    }

    /// Run `op` on `pid` as root. `start_time` pins the process's identity so a recycled
    /// pid can't be hit by mistake.
    pub fn apply(&self, pid: u32, start_time: u64, op: &Op) -> Result<(), ElevatedError> {
        let p = Proxy::new(&self.conn, self.dest.as_str(), OBJECT_PATH, INTERFACE).map_err(classify)?;
        let flags = MethodFlags::AllowInteractiveAuth.into();
        let r = match op {
            Op::Signal(s) => p.call_with_flags::<_, _, ()>("Signal", flags, &(pid, start_time, *s)),
            Op::Nice(n) => p.call_with_flags::<_, _, ()>("SetNice", flags, &(pid, start_time, *n)),
            Op::Affinity(c) => p.call_with_flags::<_, _, ()>("SetAffinity", flags, &(pid, start_time, c.iter().map(|&c| c as u32).collect::<Vec<u32>>())),
            Op::Efficiency(on) => p.call_with_flags::<_, _, ()>("SetEfficiency", flags, &(pid, start_time, *on)),
        };
        r.map(|_| ()).map_err(classify)
    }
}

/// Try `op` directly; if permission is denied, retry through the helper.
/// Blocks while an authentication dialog is open, so call it off the UI thread.
pub fn apply_with_fallback(pid: u32, start_time: u64, op: &Op) -> Result<(), String> {
    match op.apply(pid) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            match Elevated::system().and_then(|h| h.apply(pid, start_time, op)) {
                Ok(()) => Ok(()),
                Err(ElevatedError::Unavailable(_)) => Err(format!(
                    "{e}\n\nThis needs administrator rights. Install the Task Manager helper (see the README) to be asked for your password."
                )),
                Err(other) => Err(other.to_string()),
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_service_is_reported_as_unavailable() {
        // Nothing owns this name on the session bus.
        let Ok(c) = Connection::session() else { return }; // no session bus: nothing to test
        let h = Elevated::connect(Ok(c), "io.github.smartguy05.TaskMan.NoSuchHelper").unwrap();
        assert!(matches!(h.apply(1, 1, &Op::Nice(0)), Err(ElevatedError::Unavailable(_))));
    }

    #[test]
    fn fallback_passes_through_non_permission_errors() {
        // ESRCH is not "permission denied", so no helper is involved.
        let r = apply_with_fallback(u32::MAX - 1, 1, &Op::Signal(libc::SIGTERM));
        assert!(r.unwrap_err().to_lowercase().contains("no such process"));
    }
}
