//! Output contracts shared by offline validation and future bus commands.
#![forbid(unsafe_code)]
use grelot_protocol::{
    Error,
    control::{Endpoint, ICON_KEY, IconChange, Reply},
};
use serde_json::{Value, json};
use std::io::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Category {
    Failed = 1,
    Usage = 2,
    Unavailable = 3,
    NoTarget = 4,
    AccessDenied = 5,
    NotAllowed = 6,
    Confirmation = 7,
    InvalidConfig = 8,
    OutcomeUnknown = 9,
}
impl Category {
    fn details(self) -> (&'static str, &'static str) {
        match self {
            Self::Failed => ("failed", "The operation failed."),
            Self::Usage => ("invalid_arguments", "Invalid arguments."),
            Self::Unavailable => ("unavailable", "Grelot is not running or is unavailable."),
            Self::NoTarget => ("no_target", "No eligible target."),
            Self::AccessDenied => ("access_denied", "Access denied."),
            Self::NotAllowed => ("not_allowed", "Operation unavailable in the current state."),
            Self::Confirmation => ("confirmation_required", "Confirmation required."),
            Self::InvalidConfig => ("invalid_config", "Invalid configuration."),
            Self::OutcomeUnknown => (
                "outcome_unknown",
                "The operation may have taken effect. Check its outcome before retrying.",
            ),
        }
    }
}

pub enum Failure {
    Local(Category),
    Config(grelot_config::Problem),
    Remote(RemoteError),
}
pub struct RemoteError {
    category: Category,
    name: String,
}
impl Failure {
    /// Accept only the D-Bus error header. A remote body is never needed.
    pub fn remote(endpoint: &Endpoint, name: &str) -> Self {
        Self::remote_header(Some(endpoint), name)
    }

    pub fn standard_error(name: &str) -> Self {
        Self::remote_header(None, name)
    }

    fn remote_header(endpoint: Option<&Endpoint>, name: &str) -> Self {
        if name.contains('\0') || !gio::dbus_is_interface_name(name) {
            return Self::Local(Category::Failed);
        }
        let category = match name {
            "org.freedesktop.DBus.Error.InvalidArgs" => Category::Usage,
            "org.freedesktop.DBus.Error.AccessDenied" => Category::AccessDenied,
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod" => Category::Unavailable,
            _ => [
                (Error::NoTarget, Category::NoTarget),
                (Error::UnknownOutput, Category::NoTarget),
                (Error::Locked, Category::NotAllowed),
                (Error::ActionUnavailable, Category::NotAllowed),
                (Error::ConfirmationRequired, Category::Confirmation),
                (Error::InvalidConfig, Category::InvalidConfig),
            ]
            .into_iter()
            .find(|(e, _)| endpoint.is_some_and(|endpoint| e.name(endpoint) == name))
            .map_or(Category::Failed, |(_, cat)| cat),
        };
        Self::Remote(RemoteError {
            category,
            name: name.into(),
        })
    }
}
pub enum Success {
    Done,
    Sent(u32),
    Control(Reply),
}
pub enum DispatchError {
    BeforeDispatch,
    ReplyLost,
    Rejected(Failure),
}
/// A single attempt by construction. A timeout after dispatch is not a rejection.
pub fn attempt(
    mutation: bool,
    send: impl FnOnce() -> Result<Success, DispatchError>,
) -> Result<Success, Failure> {
    send().map_err(|e| match e {
        DispatchError::Rejected(Failure::Remote(mut remote))
            if matches!(
                remote.name.as_str(),
                "org.freedesktop.DBus.Error.NoReply"
                    | "org.freedesktop.DBus.Error.Timeout"
                    | "org.freedesktop.DBus.Error.TimedOut"
                    | "org.freedesktop.DBus.Error.Disconnected"
            ) =>
        {
            remote.category = if mutation {
                Category::OutcomeUnknown
            } else {
                Category::Unavailable
            };
            Failure::Remote(remote)
        }
        DispatchError::Rejected(f) => f,
        DispatchError::ReplyLost if mutation => Failure::Local(Category::OutcomeUnknown),
        _ => Failure::Local(Category::Unavailable),
    })
}

pub struct Output {
    exit: u8,
    body: String,
}
impl Output {
    pub fn write<'a>(self, stdout: &'a mut dyn Write, stderr: &'a mut dyn Write) -> u8 {
        let stream = if self.exit == 0 { stdout } else { stderr };
        if stream.write_all(self.body.as_bytes()).is_err() && self.exit == 0 {
            1
        } else {
            self.exit
        }
    }
}

fn restart(change: Option<IconChange>) -> (String, Value) {
    match change {
        None => ("".into(), json!({})),
        Some(c) => {
            let (active, requested) = (c.active.as_str(), c.requested.as_str());
            (
                format!(
                    "Restart pending for {ICON_KEY} (active {active}, requested {requested})\n"
                ),
                json!({(ICON_KEY):{"active":active,"requested":requested}}),
            )
        }
    }
}
fn success(value: Success) -> (String, Value) {
    match value {
        Success::Done | Success::Control(Reply::Done) => (String::new(), Value::Null),
        Success::Sent(id) => (format!("{id}\n"), json!({"id":id})),
        Success::Control(Reply::Dismissed(n)) => (format!("{n}\n"), json!({"dismissed":n})),
        Success::Control(Reply::Removed(n)) => (format!("{n}\n"), json!({"removed":n})),
        Success::Control(Reply::Locked(h)) => {
            (format!("{}\n", h.as_str()), json!({"hold_id":h.as_str()}))
        }
        Success::Control(Reply::Hold(s)) => {
            (format!("{}\n", s.as_str()), json!({"state":s.as_str()}))
        }
        Success::Control(Reply::Status(s)) => {
            let (notice, pending) = restart(s.restart_pending);
            (
                format!(
                    "Revision {}\nLocked {}\nPending open {}\nVisible {}\nWaiting {}\nRetained {}\nPending {}\n{notice}",
                    s.revision,
                    s.locked,
                    s.pending_open,
                    s.visible_count,
                    s.waiting_count,
                    s.retained_count,
                    s.pending_count
                ),
                json!({
                    "revision": s.revision,
                    "snapshot": {
                        "locked": s.locked, "pending_open": s.pending_open,
                        "visible_count": s.visible_count, "waiting_count": s.waiting_count,
                        "retained_count": s.retained_count, "pending_count": s.pending_count,
                        "restart_pending": pending
                    }
                }),
            )
        }
        Success::Control(Reply::Reload(r)) => {
            let (notice, pending) = restart(r.restart_pending);
            // Applied names come from a peer. Only display known configuration paths.
            let schema = grelot_config::builtins();
            let applied = r
                .applied
                .into_iter()
                .filter(|k| schema.fields.contains_key(k))
                .collect::<Vec<_>>();
            (
                format!("Applied [{}]\n{notice}", applied.join(", ")),
                json!({"applied":applied,"restart_pending":pending}),
            )
        }
    }
}

pub fn format_output(outcome: Result<Success, Failure>, json_mode: bool) -> Output {
    match outcome {
        Ok(value) => {
            let (text, result) = success(value);
            let body = if json_mode {
                format!("{}\n", json!({"ok":true,"result":result}))
            } else {
                text
            };
            Output { exit: 0, body }
        }
        Err(error) => {
            let (category, name, detail) = match error {
                Failure::Config(problem) => {
                    (Category::InvalidConfig, None, Some(problem.to_string()))
                }
                Failure::Remote(r) => (r.category, Some(r.name), None),
                Failure::Local(cat) => (cat, None, None),
            };
            let (key, description) = category.details();
            let message = detail.as_deref().unwrap_or(description);
            let body = if json_mode {
                format!(
                    "{}\n",
                    json!({"ok":false,"error":{"category":key,"message":message,"dbus_error":name}})
                )
            } else {
                format!("grelotctl: {message}\n")
            };
            Output {
                exit: category as u8,
                body,
            }
        }
    }
}

/// The process hook has suppressed raw panic output. Preserve the selected
/// stream and format even when the command fails during execution.
pub fn guarded(
    json: bool,
    command: impl FnOnce() -> Result<Success, Failure> + std::panic::UnwindSafe,
) -> Output {
    std::panic::catch_unwind(|| format_output(command(), json))
        .unwrap_or_else(|_| format_output(Err(Failure::Local(Category::Failed)), json))
}
