use grelot_protocol::{control::*, notifications::IconMode};
use grelotctl::*;
use serde_json::{Value, json};

fn capture(result: Result<Success, Failure>, json: bool, exit: u8) -> String {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = format_output(result, json).write(&mut out, &mut err);
    assert_eq!(code, exit);
    assert!(if exit == 0 {
        err.is_empty()
    } else {
        out.is_empty()
    });
    let body = String::from_utf8(if exit == 0 { out } else { err }).unwrap();
    assert!(!body.contains("PRIVATE"));
    if json {
        assert_eq!(body.lines().count(), 1);
    }
    body
}

#[test]
fn exit_stream_matrix() {
    let endpoint = Endpoint::new("isolated").unwrap();
    let prefix = "io.github.isolated.Grelot.Control1.Error.";
    let fixture = [
        (0, "ok", "", ""),
        (1, "failed", "StorageFailed", "The operation failed."),
        (1, "failed", "FutureError", "The operation failed."),
        (
            2,
            "invalid_arguments",
            "org.freedesktop.DBus.Error.InvalidArgs",
            "Invalid arguments.",
        ),
        (
            3,
            "unavailable",
            "",
            "Grelot is not running or is unavailable.",
        ),
        (4, "no_target", "NoTarget", "No eligible target."),
        (4, "no_target", "UnknownOutput", "No eligible target."),
        (
            5,
            "access_denied",
            "org.freedesktop.DBus.Error.AccessDenied",
            "Access denied.",
        ),
        (
            6,
            "not_allowed",
            "Locked",
            "Operation unavailable in the current state.",
        ),
        (
            6,
            "not_allowed",
            "ActionUnavailable",
            "Operation unavailable in the current state.",
        ),
        (
            7,
            "confirmation_required",
            "ConfirmationRequired",
            "Confirmation required.",
        ),
        (
            8,
            "invalid_config",
            "InvalidConfig",
            "Invalid configuration.",
        ),
        (
            9,
            "outcome_unknown",
            "",
            "The operation may have taken effect. Check its outcome before retrying.",
        ),
    ];
    for (exit, category, name, message) in fixture {
        let remote = if name.is_empty() {
            None
        } else if name.contains('.') {
            Some(name.into())
        } else {
            Some(format!("{prefix}{name}"))
        };
        for json_mode in [false, true] {
            let mut attempts = 0;
            let result = attempt(true, || {
                attempts += 1;
                match exit {
                    0 => Ok(Success::Done),
                    3 => Err(DispatchError::BeforeDispatch),
                    9 => Err(DispatchError::ReplyLost),
                    _ => Err(DispatchError::Rejected(Failure::remote(
                        &endpoint,
                        remote.as_ref().unwrap(),
                    ))),
                }
            });
            assert_eq!(attempts, 1);
            let actual = capture(result, json_mode, exit);
            let expected = match (json_mode, exit) {
                (true, 0) => json!({"ok":true,"result":null}),
                (true, _) => {
                    json!({"ok":false,"error":{"category":category,"message":message,"dbus_error":remote}})
                }
                (false, 0) => json!(""),
                (false, _) => json!(format!("grelotctl: {message}\n")),
            };
            let observed: Value = if json_mode {
                serde_json::from_str(&actual).unwrap()
            } else {
                json!(actual)
            };
            println!(
                "CLI exit={exit} stream={} json={json_mode} expected={expected} observed={observed}",
                if exit == 0 { "stdout" } else { "stderr" }
            );
            assert_eq!(observed, expected);
        }
    }
    capture(attempt(false, || Err(DispatchError::ReplyLost)), true, 3);
    capture(Err(Failure::remote(&endpoint, "PRIVATE body\n")), true, 1);
    capture(
        Err(Failure::remote(
            &endpoint,
            "org.freedesktop.DBus.Error.ServiceUnknown",
        )),
        true,
        3,
    );
}
#[test]
fn scalars_status_and_reload() {
    assert_eq!(capture(Ok(Success::Sent(77)), false, 0), "77\n");
    assert_eq!(
        capture(Ok(Success::Control(Reply::Removed(0))), false, 0),
        "0\n"
    );
    assert_eq!(
        capture(
            Ok(Success::Control(Reply::Locked(
                HoldId::new("opaque".into()).unwrap()
            ))),
            false,
            0
        ),
        "opaque\n"
    );
    let bulk = capture(Ok(Success::Control(Reply::Dismissed(3))), true, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&bulk).unwrap(),
        json!({"ok":true,"result":{"dismissed":3}})
    );
    let restart_pending = Some(IconChange {
        active: IconMode::Multi,
        requested: IconMode::Static,
    });
    for status in [true, false] {
        let reply = || {
            Ok(Success::Control(if status {
                Reply::Status(Status {
                    revision: 91,
                    locked: false,
                    pending_open: true,
                    visible_count: 2,
                    waiting_count: 1,
                    retained_count: 0,
                    pending_count: 4,
                    restart_pending,
                })
            } else {
                Reply::Reload(Reload {
                    applied: vec!["layout.margin".into(), "PRIVATE".into()],
                    restart_pending,
                })
            }))
        };
        let body: Value = serde_json::from_str(&capture(reply(), true, 0)).unwrap();
        let data = &body["result"];
        let fields = if status {
            assert_eq!(data["revision"], 91);
            assert_eq!(data["snapshot"].as_object().unwrap().len(), 7);
            &data["snapshot"]
        } else {
            assert_eq!(data["applied"], json!(["layout.margin"]));
            data
        };
        assert_eq!(
            fields["restart_pending"],
            json!({"behavior.icon_mode":{"active":"multi","requested":"static"}})
        );
        assert!(
            capture(reply(), false, 0)
                .contains("behavior.icon_mode (active multi, requested static)")
        );
    }
}

#[test]
fn transport_headers_keep_their_name_without_replaying() {
    let endpoint = Endpoint::new("isolated").unwrap();
    for suffix in ["NoReply", "TimedOut", "Timeout", "Disconnected"] {
        let name = format!("org.freedesktop.DBus.Error.{suffix}");
        for (mutation, exit) in [(true, 9), (false, 3)] {
            let result = attempt(mutation, || {
                Err(DispatchError::Rejected(Failure::remote(&endpoint, &name)))
            });
            let body: Value = serde_json::from_str(&capture(result, true, exit)).unwrap();
            assert_eq!(body["error"]["dbus_error"], name);
        }
    }
}
