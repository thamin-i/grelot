use glib::{Variant, VariantTy, variant::ToVariant};
use grelot_protocol::{Error, control as c, interface as i, notifications as n};
use std::collections::{BTreeMap, BTreeSet};

type Dict = BTreeMap<String, Variant>;
fn endpoint() -> c::Endpoint {
    c::Endpoint::new("fixture_01").unwrap()
}
fn cases(key: &str) -> Vec<String> {
    let cases: toml::Table = toml::from_str(include_str!("../../../tests/cases.toml")).unwrap();
    cases[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().into())
        .collect()
}
const FIXTURES: &str = include_str!("../../../tests/fixtures/interfaces.txt");
#[test]
fn introspection_and_signatures() {
    let control = endpoint();
    assert_eq!(control.name(), "io.github.fixture_01.Grelot.Control1");
    assert_eq!(control.path(), "/io/github/fixture_01/Grelot/Control1");
    for name in ["", "9bad", "a.b", "<owner>", "a-b", "a/b", &"a".repeat(256)] {
        assert!(c::Endpoint::new(name).is_err());
    }
    assert_eq!(n::PATH, "/org/freedesktop/Notifications");
    assert_eq!(n::NAME, "org.freedesktop.Notifications");
    let (standard, private) = FIXTURES
        .strip_prefix("Notifications\n")
        .unwrap()
        .split_once("Control1\n")
        .unwrap();
    for (name, xml, members, expected) in [
        (n::NAME, n::introspection(), i::STANDARD, standard),
        (control.name(), control.introspection(), i::CONTROL, private),
    ] {
        let info = gio::DBusNodeInfo::for_xml(&xml)
            .unwrap()
            .lookup_interface(name)
            .unwrap();
        let mut actual = BTreeSet::new();
        for m in members {
            let reply = if let Some(args) = m.output {
                assert!(info.lookup_method(m.name).is_some());
                let bad = (123_i64,).to_variant();
                if name == n::NAME {
                    assert!(matches!(
                        n::Request::parse(m.name, &bad),
                        Err(Error::InvalidArgs)
                    ))
                } else {
                    assert!(matches!(
                        c::Request::parse(m.name, &bad),
                        Err(Error::InvalidArgs)
                    ))
                }
                i::signature(args)
            } else {
                assert!(info.lookup_signal(m.name).is_some());
                "signal".into()
            };
            assert!(actual.insert(format!("{} {} {reply}", m.name, i::signature(m.input))));
        }
        assert_eq!(actual, expected.lines().map(String::from).collect())
    }
    let names = |member: &str| {
        i::STANDARD
            .iter()
            .find(|m| m.name == member)
            .unwrap()
            .input
            .iter()
            .map(|a| a.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names("Notify"),
        [
            "app_name",
            "replaces_id",
            "app_icon",
            "summary",
            "body",
            "actions",
            "hints",
            "expire_timeout"
        ]
    );
}
fn notify(hints: Dict, timeout: i32) -> Variant {
    (
        "app",
        19u32,
        "icon",
        "summary",
        "body",
        vec!["A", "Name"],
        hints,
        timeout,
    )
        .to_variant()
}
fn notification(v: &Variant) -> Box<n::Notification> {
    let n::Request::Notify(n) = n::Request::parse("Notify", v).unwrap() else {
        panic!()
    };
    n
}
#[test]
fn standard_round_trip_and_signals() {
    let body = notify(Dict::new(), -1);
    let note = notification(&body);
    assert_eq!(
        (
            &*note.app_name,
            note.replaces_id,
            &*note.app_icon,
            &*note.summary,
            &*note.body,
            note.expire_timeout
        ),
        ("app", 19, "icon", "summary", "body", -1)
    );
    assert_eq!(note.actions, ["A", "Name"]);
    assert_eq!(n::Request::Notify(note).encode(), ("Notify", body));
    assert!(matches!(
        n::Request::parse("Notify", &notify(Dict::new(), -2)),
        Err(Error::InvalidArgs)
    ));
    let info = n::Reply::server_information();
    assert_eq!(
        info.encode(),
        ("Grelot", "Thamin", env!("CARGO_PKG_VERSION"), "1.3").to_variant()
    );
    for (req, reply) in [
        (n::Request::GetServerInformation, info),
        (
            n::Request::GetCapabilities,
            n::Reply::Capabilities(n::IconMode::Static.capabilities()),
        ),
        (n::Request::CloseNotification(42), n::Reply::Closed),
        (n::Request::Notify(Box::default()), n::Reply::Id(42)),
    ] {
        let (name, v) = req.encode();
        assert_eq!(n::Request::parse(name, &v).unwrap().encode(), (name, v));
        assert_eq!(n::Reply::parse(name, &reply.encode()).unwrap(), reply);
    }
    for (name, v) in [
        ("ActionInvoked", (7u32, "exact").to_variant()),
        ("ActivationToken", (7u32, "token").to_variant()),
        ("NotificationClosed", (7u32, 2u32).to_variant()),
    ] {
        assert_eq!(n::Signal::parse(name, &v).unwrap().encode(), (name, v));
    }
}
#[test]
fn hints_categories_and_capabilities() {
    for (mode, exclude) in [
        (n::IconMode::Multi, "icon-static"),
        (n::IconMode::Static, "icon-multi"),
    ] {
        let mut expected = cases("capabilities");
        expected.retain(|v| v != exclude);
        expected.sort();
        let mut got = mode.capabilities();
        got.sort();
        assert_eq!(got.len(), 9);
        assert_eq!(got, expected);
    }
    let mut hints = Dict::new();
    for key in cases("hints") {
        let val = match key.as_str() {
            "urgency" => 2u8.to_variant(),
            "x" | "y" => (-123i32).to_variant(),
            "action-icons" | "resident" | "transient" | "suppress-sound" => true.to_variant(),
            "image-data" | "image_data" | "icon_data" => {
                (1, 1, 3, false, 8, 3, vec![1u8, 2, 3]).to_variant()
            }
            "desktop-entry" | "image-path" | "image_path" | "sound-name" | "sound-file"
            | "category" => key.to_variant(),
            _ => panic!(),
        };
        hints.insert(key, val);
    }
    assert_eq!(hints.len(), 16);
    let wire = notify(hints.clone(), 0);
    assert_eq!(n::Request::Notify(notification(&wire)).encode().1, wire);
    for category in cases("categories")
        .into_iter()
        .chain(["custom.example".into()])
    {
        hints.insert("category".into(), category.to_variant());
        assert_eq!(
            notification(&notify(hints.clone(), 0))
                .hints
                .category
                .unwrap(),
            category
        );
    }
    for key in cases("hints") {
        let mut bad = hints.clone();
        bad.insert(key.clone(), 5u64.to_variant());
        let mut expected = hints.clone();
        expected.remove(&key);
        let note = notification(&notify(bad, 5));
        assert_eq!(n::Request::Notify(note).encode().1, notify(expected, 5));
    }
    hints.insert("unknown".into(), true.to_variant());
    hints.insert("urgency".into(), 99u8.to_variant());
    hints.insert("synchronous".into(), "".to_variant());
    hints.insert("x-dunst-stack-tag".into(), "last".to_variant());
    hints.insert("private-synchronous".into(), "chosen".to_variant());
    for (v, want) in [
        ((-1).to_variant(), None),
        (0.to_variant(), Some(0)),
        (100.to_variant(), Some(100)),
        (101.to_variant(), None),
        (1u32.to_variant(), None),
    ] {
        hints.insert("value".into(), v);
        let h = notification(&notify(hints.clone(), 0)).hints;
        assert_eq!(h.urgency(), n::Urgency::Normal);
        assert_eq!(h.coordinates(), Some((-123, -123)));
        assert_eq!(h.stack_tag(), Some("chosen"));
        assert_eq!(h.progress(), want);
    }
}
#[test]
fn error_bodies_and_routing() {
    let call = gio::DBusMessage::new();
    call.set_serial(89);
    call.set_sender(Some(":1.23"));
    let unknown = Error::UnknownClose.reply(&endpoint(), &call);
    assert_eq!(unknown.message_type(), gio::DBusMessageType::Error);
    assert_eq!(unknown.destination().as_deref(), Some(":1.23"));
    assert_eq!(unknown.reply_serial(), 89);
    assert!(unknown.body().is_none());
    let stale = Error::StaleReplacement.reply(&endpoint(), &call);
    assert_eq!(
        stale.error_name().as_deref(),
        Some("org.freedesktop.DBus.Error.InvalidArgs")
    );
    let text = stale.body().unwrap().get::<(String,)>().unwrap().0;
    assert!(text.contains("replaces_id") && text.contains("live"));
}
fn selectors(entries: &[(&str, Variant)]) -> Variant {
    let dict = Variant::array_from_iter_with_type(
        VariantTy::new("{sv}").unwrap(),
        entries
            .iter()
            .map(|(key, v)| Variant::from_dict_entry(&key.to_variant(), &v.to_variant())),
    );
    Variant::tuple_from_iter([dict])
}
#[test]
fn rejected_inputs_never_dispatch() {
    let mut count = 0;
    let mut send = |name, v: &Variant| c::Request::parse(name, v).map(|_| count += 1);
    let id = ("id", 1u32.to_variant());
    let output = ("output", "DP-1".to_variant());
    for name in [
        "Focus",
        "Dismiss",
        "ShowActions",
        "InvokeDefault",
        "ToggleExpand",
        "DismissAll",
        "Next",
        "Previous",
    ] {
        for bad in [
            vec![id.clone(), id.clone()],
            vec![output.clone(), output.clone()],
            vec![("id", 0u32.to_variant())],
            vec![("output", "".to_variant())],
            vec![("output", true.to_variant())],
            vec![("id", 5i32.to_variant())],
            vec![output.clone(), ("idd", 1u32.to_variant())],
        ] {
            assert_eq!(send(name, &selectors(&bad)), Err(Error::InvalidArgs));
        }
    }
    for name in ["Next", "Previous", "DismissAll"] {
        assert_eq!(
            send(name, &selectors(std::slice::from_ref(&id))),
            Err(Error::InvalidArgs)
        )
    }
    assert_eq!(
        send("PurgePending", &(false,).to_variant()),
        Err(Error::ConfirmationRequired)
    );
    assert_eq!(send("Unlock", &("",).to_variant()), Err(Error::InvalidArgs));
    assert_eq!(count, 0);
    let c::Request::Focus(t) = c::Request::parse("Focus", &selectors(&[id, output])).unwrap()
    else {
        panic!()
    };
    assert_eq!(t.id.unwrap().get(), 1);
    assert_eq!(t.scope.output.as_deref(), Some("DP-1"));
}

#[test]
fn all_control_messages() {
    let changes = BTreeMap::from([(
        "behavior.icon_mode",
        ("multi".to_variant(), "static".to_variant()),
    )]);
    let snapshot = BTreeMap::from([
        ("locked", true.to_variant()),
        ("pending_open", false.to_variant()),
        ("visible_count", 1u32.to_variant()),
        ("waiting_count", 2u32.to_variant()),
        ("retained_count", 3u32.to_variant()),
        ("pending_count", 4u64.to_variant()),
        ("restart_pending", changes.to_variant()),
    ]);
    assert_eq!(snapshot.len(), 7);
    let methods = cases("methods");
    assert_eq!(methods.len(), 16);
    for method in methods {
        let name = method.as_str();
        let v = match name {
            "GetStatus" | "OpenPending" | "Lock" | "Reload" => ().to_variant(),
            "PurgePending" => (true,).to_variant(),
            "Unlock" | "CheckHold" | "LockWithId" => ("private",).to_variant(),
            _ => selectors(&[]),
        };
        let request = c::Request::parse(name, &v).unwrap();
        assert_eq!(request.encode(), (name, v));
        let reply = match name {
            "GetStatus" => (19u64, &snapshot).to_variant(),
            "Reload" => (vec!["layout.margin"], &changes).to_variant(),
            "Lock" | "LockWithId" => ("private",).to_variant(),
            "CheckHold" => ("pending",).to_variant(),
            "PurgePending" => (55u64,).to_variant(),
            "DismissAll" => (42u32,).to_variant(),
            _ => ().to_variant(),
        };
        let parsed = c::Reply::parse(name, &reply).unwrap();
        assert_eq!(parsed.encode(), reply);
        if let c::Reply::Reload(r) = parsed {
            let change = r.restart_pending.unwrap();
            assert_eq!(change.active, n::IconMode::Multi);
            assert_eq!(change.requested, n::IconMode::Static);
        }
    }
    let mut future = snapshot.clone();
    future.insert("extra", "secret".to_variant());
    assert_eq!(
        c::Reply::parse("GetStatus", &(19u64, future).to_variant())
            .unwrap()
            .encode(),
        (19u64, snapshot).to_variant()
    );
    let signal = c::StatusChanged(88).encode();
    assert_eq!(signal, ("StatusChanged", (88u64,).to_variant()));
    assert_eq!(c::StatusChanged::parse(signal.0, &signal.1).unwrap().0, 88);
}

#[test]
fn complete_unique_action_pairs() {
    let notification = n::Notification {
        actions: ["default", "Ouvrir", "x", "A", "default", "B", "tail"]
            .map(String::from)
            .into(),
        ..Default::default()
    };
    assert_eq!(
        notification.action_pairs().collect::<Vec<_>>(),
        [("default", "Ouvrir"), ("x", "A")]
    );
}

#[test]
fn stacking_tag_aliases_skip_invalid_values_and_commit_to_the_first_usable_value() {
    let keys = [
        "synchronous",
        "private-synchronous",
        "x-canonical-private-synchronous",
        "x-dunst-stack-tag",
    ];
    for index in 0..keys.len() {
        let hints = keys
            .iter()
            .enumerate()
            .map(|(i, key)| {
                let value = match i.cmp(&index) {
                    std::cmp::Ordering::Less if i % 2 == 0 => 5u32.to_variant(),
                    std::cmp::Ordering::Less => "".to_variant(),
                    std::cmp::Ordering::Equal => "selected-even-if-unmatched".to_variant(),
                    std::cmp::Ordering::Greater => "another-live-tag".to_variant(),
                };
                (key.to_string(), value)
            })
            .collect();
        let notice = notification(&notify(hints, 0));
        assert_eq!(notice.hints.stack_tag(), Some("selected-even-if-unmatched"));
    }
}
