use grelot_core::*;
use std::collections::{BTreeMap, BTreeSet};

const A: Output = 1;
const B: Output = 2;
fn outputs(a: usize, b: usize) -> Outputs {
    Outputs {
        active: BTreeMap::from([
            (
                A,
                OutputInfo {
                    slots: a,
                    fullscreen: false,
                },
            ),
            (
                B,
                OutputInfo {
                    slots: b,
                    fullscreen: false,
                },
            ),
        ]),
        focused: Some(A),
        fallback: Some(B),
    }
}
fn notice(urgency: Urgency, timeout: i32) -> Notice {
    Notice {
        app_name: "app".into(),
        summary: "".into(),
        body: "".into(),
        category: None,
        tag: None,
        actions: vec![],
        urgency,
        resident: false,
        transient: false,
        timeout,
        output: A,
        image: None,
        adapter_bytes: 0,
        raw_image_bytes: 0,
    }
}
fn action_notice(timeout: i32) -> Notice {
    let mut n = notice(Urgency::Normal, timeout);
    n.actions.push(Action {
        key: "default".into(),
        label: "Open".into(),
    });
    n
}
fn send(sender: Sender, replaces: Option<Id>, notice: Notice) -> Event {
    Event::Notify {
        request: 1,
        sender,
        replaces,
        notice,
        wall_timestamp: 11,
    }
}

struct Trace {
    engine: Engine,
    replay: Engine,
}
impl Trace {
    fn with(settings: Settings) -> Self {
        let engine = Engine::new(settings, outputs(5, 5));
        Self {
            replay: engine.clone(),
            engine,
        }
    }
    fn new() -> Self {
        Self::with(Settings::default())
    }
    fn step(&mut self, at: Millis, event: Event) -> Vec<Effect> {
        let second = self.replay.step(at, event.clone());
        let first = self.engine.step(at, event);
        assert!(self.engine == self.replay, "replay state diverged");
        assert_eq!(first, second);
        assert!(self.engine.check_invariants(), "invariants at {at}");
        first
    }
    fn send(&mut self, at: Millis, owner: Sender, replaces: Option<Id>, n: Notice) -> Revision {
        accepted(&self.step(at, send(owner, replaces, n)))
    }
    fn ack(&mut self, at: Millis, id: Id) -> View {
        let v = self.engine.item(id).unwrap().view().unwrap();
        self.step(at, Event::Presented(v));
        v
    }
    fn wake(&mut self, at: Millis) -> Vec<Effect> {
        let d = self.engine.next_deadline().unwrap();
        self.step(at, Event::Wake(d))
    }
    fn close(&mut self, at: Millis, owner: Sender, id: Id) -> Vec<Effect> {
        self.step(
            at,
            Event::Close {
                request: 1,
                sender: owner,
                id,
            },
        )
    }
    fn assert_pending(&self, ids: &[Id]) {
        let actual: Vec<_> = self
            .engine
            .pending()
            .map(|item| item.revision().id)
            .collect();
        assert_eq!(
            actual.iter().copied().collect::<BTreeSet<_>>(),
            ids.iter().copied().collect()
        );
        assert_eq!(actual.len(), ids.len());
    }
    fn state(&self, id: Id) -> Option<State> {
        self.engine.item(id).map(|i| i.state())
    }
}
fn accepted(effects: &[Effect]) -> Revision {
    effects
        .iter()
        .find_map(|e| match e {
            Effect::Reply(_, Ok(Reply::Accepted(v))) => Some(*v),
            _ => None,
        })
        .expect("accepted notification")
}
fn closed(effects: &[Effect]) -> Vec<(Sender, Id, Reason)> {
    effects
        .iter()
        .filter_map(|e| match *e {
            Effect::Closed {
                recipient,
                id,
                reason,
            } => Some((recipient, id, reason)),
            _ => None,
        })
        .collect()
}
fn reply(effects: &[Effect], req: Request, want: Result<Reply, Error>) {
    assert!(
        effects.contains(&Effect::Reply(req, want)),
        "effects have no expected reply"
    );
}
fn target(id: Id) -> Target {
    Target {
        id: Some(id),
        output: None,
    }
}

#[test]
fn timeout_matrix_120() {
    let mut cases = 0;
    for override_critical in [false, true] {
        for urgency in [Urgency::Low, Urgency::Normal, Urgency::Critical] {
            // Columns: ordinary, transient, resident, both.
            // Each cell gives the disposition when its timer is due.
            let table = if urgency != Urgency::Critical {
                [
                    ["reject"; 4],
                    ["retain", "close", "retain", "none"],
                    ["none"; 4],
                    ["close", "close", "retain", "none"],
                    ["close", "close", "retain", "none"],
                ]
            } else if override_critical {
                [
                    ["reject"; 4],
                    ["none"; 4],
                    ["none"; 4],
                    ["close", "close", "retain", "none"],
                    ["close", "close", "retain", "none"],
                ]
            } else {
                [
                    ["reject"; 4],
                    ["none"; 4],
                    ["none"; 4],
                    ["none"; 4],
                    ["none"; 4],
                ]
            };
            for (row, timeout) in [-2, -1, 0, 250, i32::MAX].into_iter().enumerate() {
                for (col, (resident, transient)) in
                    [(false, false), (false, true), (true, false), (true, true)]
                        .into_iter()
                        .enumerate()
                {
                    let mut t = Trace::with(Settings {
                        critical_respect_timeout: override_critical,
                        ..Settings::default()
                    });
                    let want = table[row][col];
                    let mut n = notice(urgency, timeout);
                    n.resident = resident;
                    n.transient = transient;
                    let effects = t.step(0, send(4, None, n));
                    let got = if t.engine.items().next().is_none() {
                        reply(&effects, 1, Err(Error::InvalidArgs));
                        "reject"
                    } else {
                        let id = accepted(&effects).id;
                        t.assert_pending(if transient {
                            &[]
                        } else {
                            std::slice::from_ref(&id)
                        });
                        assert!(t.engine.next_deadline().is_none());
                        t.ack(100, id);
                        if let Some(deadline) = t.engine.next_deadline() {
                            let duration = if timeout == -1 { 5000 } else { timeout as u64 };
                            assert_eq!(deadline.due, 100 + duration);
                            // An early callback can only rearm the same deadline.
                            t.wake(deadline.due - 1);
                            assert_eq!(t.state(id), Some(State::Visible));
                            let effects = t.wake(deadline.due);
                            assert!(t.engine.next_deadline().is_none());
                            match t.state(id) {
                                None => {
                                    assert_eq!(closed(&effects), [(4, id, Reason::Expired)]);
                                    "close"
                                }
                                Some(State::Retained) => {
                                    assert!(closed(&effects).is_empty());
                                    "retain"
                                }
                                state => panic!("invalid state after wake {state:?}"),
                            }
                        } else {
                            "none"
                        }
                    };
                    assert_eq!(got, want);
                    println!(
                        "TIMEOUT timeout={timeout} urgency={urgency:?} resident={resident} transient={transient} critical_override={override_critical} expected={want} observed={got}"
                    );
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 120);
}

#[test]
fn ownership_and_replacement_order() {
    for (first, second) in [(2, 3), (3, 2)] {
        let mut t = Trace::with(Settings {
            limits: Limits {
                count: 5,
                bytes: 64,
                critical_count: 1,
                critical_bytes: 4,
            },
            ..Settings::default()
        });
        let original = t.send(0, 1, None, action_notice(500));
        let identical = t.send(0, 1, None, action_notice(500));
        assert_ne!(original.id, identical.id);
        let old = t.ack(0, original.id);
        reply(&t.close(1, first, original.id), 1, Err(Error::AccessDenied));
        reply(
            &t.step(
                1,
                send(first, Some(original.id), notice(Urgency::Normal, -1)),
            ),
            1,
            Err(Error::AccessDenied),
        );
        t.step(2, Event::Disconnect(1));
        assert!(
            t.step(
                2,
                Event::Action {
                    source: ActionSource::Toast(old),
                    key: "default".into(),
                    token: None
                }
            )
            .is_empty()
        );
        let mut big = action_notice(555);
        big.adapter_bytes = 100;
        let before = t.engine.item(original.id).unwrap().clone();
        reply(
            &t.step(2, send(first, Some(original.id), big)),
            1,
            Err(Error::LimitsExceeded),
        );
        assert_eq!(t.engine.item(original.id).unwrap(), &before);
        assert_eq!(before.owner(), None);
        let replaced = t.send(3, first, Some(original.id), action_notice(600));
        assert_eq!(replaced.id, original.id);
        reply(
            &t.step(3, send(second, Some(original.id), action_notice(700))),
            1,
            Err(Error::AccessDenied),
        );
        assert_eq!(t.engine.item(original.id).unwrap().owner(), Some(first));
        t.ack(3, original.id);
        assert_eq!(
            closed(&t.close(4, first, original.id)),
            [(first, original.id, Reason::Client)]
        );
        assert!(closed(&t.close(4, first, identical.id)).is_empty());
        println!("OWNERSHIP first={first} second={second} winner={first}");
    }
}

#[test]
fn replacement_preserves_slots_and_pending() {
    let mut t = Trace::with(Settings {
        max_visible: 1,
        ..Settings::default()
    });
    let id = t.send(0, 1, None, notice(Urgency::Normal, -1)).id;
    let waiting = t.send(0, 1, None, notice(Urgency::Normal, -1)).id;
    let arrival = t.engine.item(id).unwrap().arrival();
    let first = t.ack(0, id);
    let stale = t.engine.next_deadline().unwrap();
    let r = t.send(10, 1, Some(waiting), notice(Urgency::Normal, 2500));
    assert_eq!(r.id, waiting);
    assert_eq!(t.state(waiting), Some(State::Waiting));
    let mut latest = first.revision;
    for revision in 0..100 {
        let mut n = notice(Urgency::Normal, -1);
        n.summary = format!("update {revision}");
        n.transient = revision % 2 == 0;
        let effects = t.step(100, send(1, Some(id), n));
        assert!(closed(&effects).is_empty());
        let r = accepted(&effects);
        assert_eq!(r.id, id);
        assert_ne!(r, latest);
        latest = r;
        assert_eq!(t.engine.item(id).unwrap().arrival(), arrival);
        assert_eq!(t.engine.remaining(id), Some(5000));
        assert!(t.engine.next_deadline().is_none());
    }
    assert!(t.step(100, Event::Presented(first)).is_empty());
    assert!(t.step(100, Event::Wake(stale)).is_empty());
    t.assert_pending(&[id, waiting]);
    assert_eq!(t.engine.item(id).unwrap().notice().summary, "update 99");
    t.ack(100, id);
    t.wake(5100);
    assert_eq!(t.state(id), Some(State::Retained));
    t.ack(5100, waiting);
    let same = t.send(5100, 1, Some(id), notice(Urgency::Normal, -1));
    assert_eq!(same.id, id);
    assert_eq!(t.state(id), Some(State::Waiting));
    assert_eq!(t.engine.item(id).unwrap().arrival(), arrival);
    assert_eq!(t.engine.remaining(id), Some(5000));
}

#[test]
fn exact_tag_groups_filter_before_retiring() {
    let mut t = Trace::with(Settings {
        max_visible: 1,
        persistent: true,
        ..Settings::default()
    });
    let tagged = |app: &str, tag: &str, urgency, resident, output| {
        let mut n = notice(urgency, -1);
        n.app_name = app.into();
        n.tag = Some(tag.into());
        n.resident = resident;
        n.output = output;
        n
    };
    let standard = || tagged("App", "Desktop", Urgency::Normal, false, A);
    let first = t.send(0, 1, None, standard()).id;
    t.ack(0, first);
    t.wake(5000);
    let newest = t.send(5000, 2, None, standard()).id;
    let newer_protected = t
        .send(
            5000,
            3,
            None,
            tagged("App", "Desktop", Urgency::Critical, false, B),
        )
        .id;
    let resident = t
        .send(
            5000,
            4,
            None,
            tagged("App", "Desktop", Urgency::Low, true, B),
        )
        .id;
    let other_owner = t.send(5000, 5, None, standard()).id;
    let case = t
        .send(
            5000,
            6,
            None,
            tagged("app", "Desktop", Urgency::Normal, false, B),
        )
        .id;
    let case_tag = t
        .send(
            5000,
            6,
            None,
            tagged("App", "desktop", Urgency::Normal, false, B),
        )
        .id;
    let empty = t
        .send(
            5000,
            6,
            None,
            tagged("", "Desktop", Urgency::Normal, false, B),
        )
        .id;
    let unmatched = t
        .send(
            5000,
            6,
            None,
            tagged("App", "chosen-unmatched", Urgency::Normal, false, B),
        )
        .id;
    t.step(5000, Event::Disconnect(1));
    let first_arrival = t.engine.item(first).unwrap().arrival();
    t.send(5000, 7, Some(first), standard()); // Original arrival stays oldest.
    assert_eq!(t.engine.item(first).unwrap().arrival(), first_arrival);
    t.step(5000, Event::Disconnect(7));
    t.step(5000, Event::Disconnect(2));
    let old_arrival = t.engine.item(newest).unwrap().arrival();
    let mut oversized = standard();
    oversized.adapter_bytes = 64 << 20;
    reply(
        &t.step(5000, send(8, None, oversized)),
        1,
        Err(Error::LimitsExceeded),
    );
    assert!(t.engine.item(newest).is_some());
    reply(
        &t.step(5000, send(8, Id::new(999), standard())),
        1,
        Err(Error::StaleReplacement),
    );
    let effects = t.step(5000, send(8, None, standard()));
    let final_id = accepted(&effects).id;
    assert_ne!(final_id, newest);
    assert!(t.engine.item(newest).is_none());
    assert!(closed(&effects).is_empty()); // The displaced sender disconnected.
    assert!(effects.contains(&Effect::InvalidateSaved(old_arrival)));
    let next = t.step(5000, send(8, None, standard()));
    assert_eq!(closed(&next), [(8, final_id, Reason::Superseded)]);
    for id in [
        first,
        newer_protected,
        resident,
        other_owner,
        case,
        case_tag,
        empty,
        unmatched,
    ] {
        assert!(t.engine.item(id).is_some());
    }
}

#[test]
fn count_and_byte_reserves_and_limit_reduction() {
    let mut t = Trace::new();
    for _ in 0..990 {
        t.send(0, 1, None, notice(Urgency::Normal, 0));
    }
    reply(
        &t.step(0, send(1, None, notice(Urgency::Low, 0))),
        1,
        Err(Error::LimitsExceeded),
    );
    for _ in 0..10 {
        t.send(0, 1, None, notice(Urgency::Critical, 0));
    }
    reply(
        &t.step(0, send(1, None, notice(Urgency::Critical, 0))),
        1,
        Err(Error::LimitsExceeded),
    );
    assert_eq!(t.engine.items().count(), 1000);
    t.step(
        0,
        Event::Settings(Settings {
            limits: Limits {
                count: 4,
                critical_count: 1,
                ..Limits::default()
            },
            ..Settings::default()
        }),
    );
    assert_eq!(t.engine.items().count(), 1000);
    println!("RESERVE normal_ids=990 total_ids=1000 after_limit_reduction=1000");

    let mut t = Trace::new();
    let sized = |urgency, bytes| {
        let mut n = notice(urgency, 0);
        n.adapter_bytes = bytes;
        n
    };
    let normal = t
        .send(0, 1, None, sized(Urgency::Normal, (62 << 20) - 3))
        .id;
    let critical = t.send(0, 1, None, sized(Urgency::Critical, (2 << 20) - 3));
    reply(
        &t.step(0, send(1, None, notice(Urgency::Normal, 0))),
        1,
        Err(Error::LimitsExceeded),
    );
    reply(
        &t.step(0, send(1, None, notice(Urgency::Critical, 0))),
        1,
        Err(Error::LimitsExceeded),
    );
    reply(
        &t.step(0, send(1, Some(critical.id), notice(Urgency::Normal, 0))),
        1,
        Err(Error::LimitsExceeded),
    );
    let before = t.engine.item(normal).unwrap().notice().clone();
    let job = t
        .step(
            0,
            Event::DecodeImage(t.engine.item(normal).unwrap().revision()),
        )
        .iter()
        .find_map(|e| match *e {
            Effect::DecodeImage(job) => Some(job),
            _ => None,
        })
        .unwrap();
    assert!(
        t.step(
            0,
            Event::ImageReady {
                job,
                image: Some(Image(vec![0; 4].into()))
            }
        )
        .is_empty()
    );
    assert_eq!(t.engine.item(normal).unwrap().notice(), &before);
    let mut n = before;
    n.image = Some(Image(vec![1; 12].into()));
    let updated = t.send(1, 1, Some(normal), n);
    assert_eq!(updated.id, normal);
    assert!(t.engine.item(normal).unwrap().notice().image.is_none());
    assert_eq!(
        t.engine.items().map(|i| i.notice().bytes()).sum::<u64>(),
        64 << 20
    );
    assert_eq!(t.engine.item(normal).unwrap().notice().bytes(), 62 << 20);
    println!(
        "RESERVE ordinary_bytes={} total_bytes={} optional_image=omitted",
        62_u64 << 20,
        64_u64 << 20
    );
}

#[test]
fn preemption_shrink_and_output_isolation() {
    let mut t = Trace::new();
    let mut ids = Vec::new();
    for _ in 0..6 {
        ids.push(t.send(0, 1, None, notice(Urgency::Normal, -1)).id);
    }
    for &id in &ids[..5] {
        t.ack(0, id);
    }
    assert_eq!(t.state(ids[5]), Some(State::Waiting));
    let mut n = notice(Urgency::Normal, 0);
    n.output = B;
    let other = t.send(0, 1, None, n).id;
    t.ack(0, other);
    let critical = t.send(2000, 1, None, notice(Urgency::Critical, 0)).id;
    t.ack(2000, critical);
    assert_eq!(t.engine.remaining(ids[0]), Some(3000));
    assert_eq!(t.state(ids[0]), Some(State::Waiting));
    t.step(
        2000,
        Event::Settings(Settings {
            stack: Stack::NewestFirst,
            ..Settings::default()
        }),
    );
    assert_eq!(t.engine.stack(A)[0].revision.id, critical);
    assert_eq!(t.engine.stack(B)[0].revision.id, other);
    t.close(2100, 1, critical);
    assert_eq!(t.state(ids[5]), Some(State::Waiting));
    assert!(t.engine.item(ids[0]).unwrap().view().is_some());
    t.ack(2200, ids[0]);
    assert_eq!(t.engine.remaining(ids[0]), Some(3000));
    t.step(2300, Event::Outputs(outputs(2, 5)));
    for _ in 0..2 {
        t.send(2300, 1, None, notice(Urgency::Critical, 0));
    }
    let queued = t.send(2300, 1, None, notice(Urgency::Critical, 0)).id;
    assert_eq!(t.state(queued), Some(State::Waiting));
    assert!(
        t.engine
            .stack(A)
            .iter()
            .all(|v| t.engine.item(v.revision.id).unwrap().notice().urgency == Urgency::Critical)
    );
    let mut remaining = outputs(0, 5);
    remaining.active.remove(&A);
    t.step(2400, Event::Outputs(remaining));
    assert_eq!(t.engine.item(ids[0]).unwrap().notice().output, B);
    assert!(t.engine.remaining(ids[0]).unwrap() <= 3000);
    assert_eq!(t.state(other), Some(State::Visible));
}

#[test]
fn visible_time_survives_overlapping_pauses_suspend_and_preemption() {
    let mut t = Trace::with(Settings {
        max_visible: 1,
        ..Settings::default()
    });
    let id = t.send(0, 1, None, notice(Urgency::Normal, -1)).id;
    let view = t.ack(1000, id);
    let obsolete = t.engine.next_deadline().unwrap();
    let pause = |view, reason, active| Event::Pause {
        view,
        reason,
        active,
    };
    t.step(3000, pause(view, Pause::Hover, true));
    t.step(3100, pause(view, Pause::Expanded, true));
    t.step(4000, pause(view, Pause::Hover, false));
    t.step(4500, Event::Suspend(true));
    t.step(5000, pause(view, Pause::Expanded, false));
    assert!(t.engine.next_deadline().is_none());
    t.step(6000, Event::Wake(obsolete));
    t.step(20_000, Event::Suspend(false));
    assert_eq!(t.engine.remaining(id), Some(3000));
    let critical = t.send(20_000, 1, None, notice(Urgency::Critical, 0)).id;
    assert_eq!(t.state(id), Some(State::Waiting));
    t.close(30_000, 1, critical);
    let view2 = t.ack(30_100, id);
    assert_ne!(view, view2);
    assert!(t.step(30_100, pause(view, Pause::Menu, true)).is_empty());
    let deadline = t.engine.next_deadline().unwrap();
    assert_eq!(deadline.due, 33_100);
    assert_ne!(deadline.generation, obsolete.generation);
    assert!(t.step(33_100, Event::Wake(obsolete)).is_empty());
    assert!(closed(&t.wake(33_100)).is_empty());
    assert_eq!(t.state(id), Some(State::Retained));
    assert!(t.engine.next_deadline().is_none());
}

#[test]
fn equal_deadlines_follow_start_order_and_yield_after_a_batch() {
    let mut t = Trace::with(Settings {
        max_visible: 70,
        ..Settings::default()
    });
    t.step(0, Event::Outputs(outputs(70, 5)));
    let ids: Vec<_> = (0..70)
        .map(|_| t.send(0, 1, None, notice(Urgency::Normal, 50)).id)
        .collect();
    for &id in ids.iter().rev() {
        t.ack(0, id);
    }
    let closes = closed(&t.wake(60));
    assert_eq!(closes.len(), DISPATCH_LIMIT);
    let rest = closed(&t.wake(60));
    assert_eq!(
        closes
            .into_iter()
            .chain(rest)
            .map(|(_, id, _)| id)
            .collect::<Vec<_>>(),
        ids.iter().rev().copied().collect::<Vec<_>>()
    );
    assert!(t.engine.next_deadline().is_none());
}

#[test]
fn expiry_races_with_replace_close_and_action() {
    for operation in ["replace", "close", "action"] {
        for expiry_first in [true, false] {
            let mut t = Trace::new();
            let id = t.send(0, 1, None, action_notice(250)).id;
            let v = t.ack(0, id);
            let d = t.engine.next_deadline().unwrap();
            let expire = Event::Wake(d);
            let rival = match operation {
                "replace" => send(1, Some(id), action_notice(400)),
                "close" => Event::Close {
                    request: 1,
                    sender: 1,
                    id,
                },
                "action" => Event::Action {
                    source: ActionSource::Toast(v),
                    key: "default".into(),
                    token: Some("startup".into()),
                },
                _ => unreachable!(),
            };
            let (first, second) = if expiry_first {
                (expire, rival)
            } else {
                (rival, expire)
            };
            let first = t.step(250, first);
            let second = t.step(250, second);
            let expected = if expiry_first {
                Some(Reason::Expired)
            } else {
                match operation {
                    "replace" => None,
                    "close" => Some(Reason::Client),
                    _ => Some(Reason::Dismissed),
                }
            };
            assert_eq!(
                closed(&first),
                expected.map(|r| (1, id, r)).into_iter().collect::<Vec<_>>()
            );
            assert!(closed(&second).is_empty());
            if expiry_first && operation == "replace" {
                reply(&second, 1, Err(Error::StaleReplacement));
            }
            if expiry_first && operation == "close" {
                reply(&second, 1, Err(Error::UnknownClose));
            }
            if !expiry_first && operation == "action" {
                let signal_names: Vec<_> = first
                    .iter()
                    .filter_map(|e| match e {
                        Effect::ActivationToken { recipient: 1, .. } => Some("token"),
                        Effect::ActionInvoked { recipient: 1, .. } => Some("action"),
                        Effect::Closed { recipient: 1, .. } => Some("close"),
                        _ => None,
                    })
                    .collect();
                assert_eq!(signal_names, ["token", "action", "close"]);
            }
            assert_eq!(t.engine.item(id).is_none(), expected.is_some());
            println!("RACE expiry_first={expiry_first} rival={operation} close={expected:?}");
        }
    }
}

fn selection(effects: &[Effect]) -> (View, u64) {
    effects
        .iter()
        .find_map(|e| match *e {
            Effect::Selection {
                view: Some(view),
                generation,
                ..
            } => Some((view, generation)),
            _ => None,
        })
        .unwrap()
}

#[test]
fn targets_scope_and_bulk_snapshot() {
    for policy in [
        TargetPolicy::NewestFocused,
        TargetPolicy::OldestFocused,
        TargetPolicy::NewestGlobal,
        TargetPolicy::OldestGlobal,
        TargetPolicy::HighestUrgency,
    ] {
        let mut t = Trace::with(Settings {
            targeting: policy,
            max_visible: 2,
            ..Settings::default()
        });
        let oldest = t.send(0, 1, None, notice(Urgency::Low, 0)).id;
        let newest = t.send(0, 1, None, notice(Urgency::Normal, 0)).id;
        let waiting = t.send(0, 1, None, notice(Urgency::Normal, 0)).id;
        let mut critical = notice(Urgency::Critical, 0);
        critical.output = B;
        let other = t.send(0, 1, None, critical.clone()).id;
        let other_new = t.send(0, 1, None, critical).id;
        for id in [oldest, newest, other, other_new] {
            t.ack(0, id);
        }
        let expected = match policy {
            TargetPolicy::NewestFocused => newest,
            TargetPolicy::OldestFocused | TargetPolicy::OldestGlobal => oldest,
            TargetPolicy::NewestGlobal | TargetPolicy::HighestUrgency => other_new,
        };
        let focus = |target| Event::Focus { request: 2, target };
        reply(&t.step(0, focus(Target::default())), 2, Ok(Reply::Done));
        assert_eq!(t.engine.selected(), Some(expected));
        reply(
            &t.step(
                0,
                focus(Target {
                    id: Some(expected),
                    output: Some(99),
                }),
            ),
            2,
            Err(Error::UnknownOutput),
        );
        reply(&t.step(0, focus(target(waiting))), 2, Err(Error::NoTarget));
        reply(
            &t.step(
                0,
                focus(Target {
                    id: Some(other),
                    output: Some(A),
                }),
            ),
            2,
            Err(Error::NoTarget),
        );
        assert_eq!(t.engine.selected(), Some(expected));
        reply(
            &t.step(
                0,
                focus(Target {
                    id: None,
                    output: Some(A),
                }),
            ),
            2,
            Ok(Reply::Done),
        );
        assert!(matches!(t.engine.selected(),Some(id) if id==oldest || id==newest));
        let dismissed = t.step(
            0,
            Event::DismissAll {
                request: 2,
                output: Some(A),
            },
        );
        reply(&dismissed, 2, Ok(Reply::Dismissed(2)));
        assert_eq!(closed(&dismissed).len(), 2);
        assert!(t.engine.item(waiting).is_some());
        assert_eq!(t.engine.selected(), None);
        assert_eq!(t.state(other), Some(State::Visible));
    }
}

#[test]
fn selection_ignores_stale_presses_and_preserves_resident_actions() {
    let mut t = Trace::new();
    let mut resident = action_notice(500);
    resident.resident = true;
    let id = t.send(0, 1, None, resident.clone()).id;
    let other = t.send(0, 1, None, action_notice(500)).id;
    let view = t.ack(0, id);
    t.ack(0, other);
    let focus = t.step(
        50,
        Event::Focus {
            request: 1,
            target: target(id),
        },
    );
    let (_, generation) = selection(&focus);
    let focus = t.step(
        50,
        Event::SelectAction {
            view,
            generation,
            key: Some("default".into()),
        },
    );
    let (_, old) = selection(&focus);
    assert_eq!(t.engine.selected_action(), Some("default"));
    let added = t.send(50, 1, None, notice(Urgency::Low, 0)).id;
    t.ack(50, added);
    assert_eq!(t.engine.selected(), Some(id));
    let effects = t.step(100, send(1, Some(id), resident.clone()));
    let (fresh, fresh_generation) = selection(&effects);
    assert_eq!(t.engine.selected_action(), Some("default"));
    t.ack(100, id);
    let action = |source| Event::Action {
        source,
        key: "default".into(),
        token: None,
    };
    assert!(
        t.step(
            100,
            action(ActionSource::Selection {
                view,
                generation: old
            })
        )
        .is_empty()
    );
    for _ in 0..2 {
        let effects = t.step(
            100,
            action(ActionSource::Selection {
                view: fresh,
                generation: fresh_generation,
            }),
        );
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ActionInvoked { recipient: 1, .. }))
        );
        assert!(closed(&effects).is_empty());
        assert_eq!(t.engine.selected(), Some(id));
    }
    resident.actions[0].label = "Changed caption".into();
    let effects = t.step(100, send(1, Some(id), resident));
    let (fresh, fresh_generation) = selection(&effects);
    assert_eq!(t.engine.selected_action(), None);
    t.ack(100, id);
    t.step(
        100,
        Event::Navigate {
            request: 2,
            output: None,
            direction: Navigation::Next,
        },
    );
    assert_eq!(t.engine.selected(), Some(other));
    assert!(
        t.step(
            100,
            action(ActionSource::Selection {
                view: fresh,
                generation: fresh_generation
            })
        )
        .is_empty()
    );
    t.step(
        100,
        Event::Dismiss {
            request: 3,
            target: target(other),
        },
    );
    assert_eq!(t.engine.selected(), Some(added));
    t.close(100, 1, added);
    assert_eq!(t.engine.selected(), None);
    t.wake(600);
    assert_eq!(t.state(id), Some(State::Retained));
    let pending = t.step(601, Event::OpenPending { request: 1 });
    let generation = pending
        .iter()
        .find_map(|e| match *e {
            Effect::Pending {
                open: true,
                generation,
            } => Some(generation),
            _ => None,
        })
        .unwrap();
    let current = t.engine.item(id).unwrap().revision();
    let effects = t.step(
        601,
        action(ActionSource::Pending {
            revision: current,
            generation,
        }),
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ActionInvoked { recipient: 1, .. }))
    );
    assert!(closed(&effects).is_empty());
}

fn hide_generation(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .find_map(|e| match e {
            Effect::HideAll(generation) => Some(*generation),
            _ => None,
        })
        .unwrap()
}

#[test]
fn lock_fullscreen_and_delayed_completions() {
    for lock_first in [true, false] {
        for audio_first in [true, false] {
            let mut t = Trace::with(Settings {
                persistent: true,
                ..Settings::default()
            });
            let n = action_notice(-1);
            let accepted_effects = t.step(0, send(1, None, n.clone()));
            let rev = accepted(&accepted_effects);
            let old_storage = accepted_effects
                .iter()
                .find_map(|e| match *e {
                    Effect::Save { job, .. } => Some(job),
                    _ => None,
                })
                .unwrap();
            let view = t.ack(0, rev.id);
            let old_image = t
                .step(0, Event::DecodeImage(rev))
                .iter()
                .find_map(|e| match *e {
                    Effect::DecodeImage(job) => Some(job),
                    _ => None,
                })
                .unwrap();
            let pending = t.step(0, Event::OpenPending { request: 2 });
            let pending_generation = pending
                .iter()
                .find_map(|e| match *e {
                    Effect::Pending {
                        open: true,
                        generation,
                    } => Some(generation),
                    _ => None,
                })
                .unwrap();
            t.step(
                0,
                Event::InstallRecovered(vec![Recovered {
                    row: 7,
                    app_name: "app".into(),
                    summary: "old".into(),
                    plain_body: "inert".into(),
                    original_timestamp: 0,
                    urgency: Urgency::Normal,
                    category: None,
                }]),
            );
            assert_eq!(t.engine.recovered().count(), 1);
            assert_eq!(t.engine.items().count(), 1);
            t.assert_pending(&[rev.id]);
            let mut out = outputs(5, 5);
            out.active.get_mut(&A).unwrap().fullscreen = true;
            let acquisition = Event::Acquire {
                request: 11,
                hold: "z".into(),
            };
            if !lock_first {
                t.step(2000, Event::Outputs(out.clone()));
            }
            let lock = t.step(2000, acquisition);
            assert!(!lock.iter().any(|e| matches!(e, Effect::Reply(11, _))));
            let generation = hide_generation(&lock);
            if lock_first {
                t.step(2000, Event::Outputs(out));
            }
            t.step(
                2000,
                Event::Acquire {
                    request: 12,
                    hold: "a".into(),
                },
            );
            t.step(2000, Event::AutomaticLock(true));
            reply(
                &t.step(
                    2000,
                    Event::CheckHold {
                        request: 15,
                        hold: "z".into(),
                    },
                ),
                15,
                Ok(Reply::HoldStatus(HoldState::Pending)),
            );
            reply(
                &t.step(2000, Event::OpenPending { request: 2 }),
                2,
                Err(Error::Locked),
            );
            t.step(
                2000,
                Event::DismissRecovered {
                    row: 7,
                    generation: pending_generation,
                },
            );
            assert_eq!(t.engine.recovered().count(), 1);
            let first = if audio_first {
                Event::AudioSuppressed(generation)
            } else {
                Event::UiSuppressed(generation)
            };
            let second = if audio_first {
                Event::UiSuppressed(generation)
            } else {
                Event::AudioSuppressed(generation)
            };
            assert!(t.step(3000, first).is_empty());
            assert!(t.step(3000, Event::Presented(view)).is_empty());
            assert!(
                t.step(
                    3000,
                    Event::ImageReady {
                        job: old_image,
                        image: Some(Image(vec![1; 3].into()))
                    }
                )
                .is_empty()
            );
            let other = t.send(3000, 1, None, n).id;
            assert_eq!(t.state(other), Some(State::Waiting));
            assert_eq!(
                closed(&t.close(3000, 1, other)),
                [(1, other, Reason::Client)]
            );
            assert_eq!(t.engine.remaining(rev.id), Some(3000));
            let ack = t.step(3000, second);
            assert_eq!(
                ack,
                [
                    Effect::Reply(11, Ok(Reply::Hold("z".into()))),
                    Effect::Reply(12, Ok(Reply::Hold("a".into())))
                ]
            );
            reply(
                &t.step(
                    3000,
                    Event::CheckHold {
                        request: 15,
                        hold: "a".into(),
                    },
                ),
                15,
                Ok(Reply::HoldStatus(HoldState::Active)),
            );
            for (request, hold) in [(13, "z"), (14, "a")] {
                reply(
                    &t.step(
                        3000,
                        Event::Release {
                            request,
                            hold: hold.into(),
                        },
                    ),
                    request,
                    Ok(Reply::Done),
                );
                assert!(t.engine.locked());
            }
            t.step(3000, Event::AutomaticLock(false));
            assert!(!t.engine.locked());
            assert_eq!(t.state(rev.id), Some(State::Waiting));
            t.step(8000, Event::Outputs(outputs(5, 5)));
            let view = t.engine.item(rev.id).unwrap().view().unwrap();
            let shown = t.step(8000, Event::Presented(view));
            assert!(!shown.iter().any(|e| matches!(e, Effect::FirstDisplay(_))));
            assert_eq!(t.engine.next_deadline().unwrap().due, 11_000);
            assert!(!t.engine.pending_open());
            let mut replacement = action_notice(250);
            replacement.transient = true;
            let effects = t.step(8000, send(1, Some(rev.id), replacement));
            assert!(
                effects
                    .iter()
                    .any(|e| matches!(e, Effect::InvalidateSaved(_)))
            );
            let snapshot = t.engine.clone();
            assert!(
                t.step(
                    8000,
                    Event::StorageResult {
                        job: old_storage,
                        saved: true
                    }
                )
                .is_empty()
            );
            assert_eq!(snapshot, t.engine);
            t.assert_pending(&[]);
            assert_eq!(t.engine.recovered().count(), 1);
            println!(
                "SUPPRESSION lock_first={lock_first} audio_first={audio_first} confirmed_after=both"
            );
        }
    }
}

#[test]
fn cancelling_lock_invalidates_previous_suppression_acknowledgements() {
    let mut t = Trace::new();
    let first = hide_generation(&t.step(
        0,
        Event::Acquire {
            request: 1,
            hold: "first".into(),
        },
    ));
    let ended = t.step(
        0,
        Event::Release {
            request: 2,
            hold: "first".into(),
        },
    );
    assert!(ended.contains(&Effect::SuppressionEnded(first)));
    reply(&ended, 1, Err(Error::Cancelled));
    let next = hide_generation(&t.step(
        0,
        Event::Acquire {
            request: 3,
            hold: "next".into(),
        },
    ));
    assert_ne!(first, next);
    assert!(t.step(0, Event::UiSuppressed(first)).is_empty());
    assert!(t.step(0, Event::AudioSuppressed(next)).is_empty());
    reply(
        &t.step(0, Event::UiSuppressed(next)),
        3,
        Ok(Reply::Hold("next".into())),
    );
}

#[test]
fn bounded_fifo_reserves_completion_and_control_space() {
    let mut queue = BatchQueue::default();
    for index in 0..224 {
        assert_eq!(queue.push(index, false), Ok(()));
    }
    assert_eq!(queue.push(999, false), Err(999));
    assert!(queue.reserve(7));
    assert!(!queue.reserve(7));
    for index in 224..255 {
        assert_eq!(queue.push(index, true), Ok(()));
    }
    assert_eq!(queue.push(1000, true), Err(1000));
    assert_eq!(queue.complete(7, 255), Ok(()));
    assert_eq!(queue.complete(7, 256), Err(256));
    for start in [0, 64, 128, 192] {
        assert!(queue.has_events());
        assert_eq!(queue.dispatch(), (start..start + 64).collect::<Vec<_>>());
    }
    assert!(!queue.has_events());
    assert!(queue.reserve(7));
    assert!(queue.cancel(7));
}

#[test]
fn fullscreen_policy_is_per_output_and_rechecks_after_mode_changes() {
    for mode in [
        Fullscreen::CriticalOnly,
        Fullscreen::Show,
        Fullscreen::Suppress,
    ] {
        let mut t = Trace::with(Settings {
            fullscreen: mode,
            ..Settings::default()
        });
        let mut out = outputs(5, 5);
        out.active.get_mut(&A).unwrap().fullscreen = true;
        t.step(0, Event::Outputs(out));
        let normal = t.send(0, 1, None, notice(Urgency::Normal, 500)).id;
        let critical = t.send(0, 1, None, notice(Urgency::Critical, 500)).id;
        let mut n = notice(Urgency::Normal, 500);
        n.output = B;
        let other = t.send(0, 1, None, n).id;
        assert_eq!(
            t.engine.item(normal).unwrap().view().is_some(),
            mode == Fullscreen::Show
        );
        assert_eq!(
            t.engine.item(critical).unwrap().view().is_some(),
            mode != Fullscreen::Suppress
        );
        assert_eq!(t.engine.item(normal).unwrap().notice().output, A);
        t.ack(0, other);
        assert_eq!(t.state(other), Some(State::Visible));
        t.step(
            200,
            Event::Settings(Settings {
                fullscreen: Fullscreen::Show,
                ..Settings::default()
            }),
        );
        assert!(t.engine.item(normal).unwrap().view().is_some());
        assert!(t.engine.item(critical).unwrap().view().is_some());
        assert_eq!(t.engine.remaining(other), Some(300));
    }
}

#[test]
fn hover_modes_only_pause_the_target_and_resume_elapsed_time() {
    for mode in [Hover::Always, Hover::DefaultOnly, Hover::Never] {
        let mut t = Trace::with(Settings {
            hover: mode,
            ..Settings::default()
        });
        let ordinary = t.send(0, 1, None, notice(Urgency::Normal, -1)).id;
        let explicit = t.send(0, 1, None, notice(Urgency::Normal, 5000)).id;
        let adjacent = t.send(0, 1, None, notice(Urgency::Normal, 5000)).id;
        let first = t.ack(0, ordinary);
        let second = t.ack(0, explicit);
        t.ack(0, adjacent);
        for view in [first, second] {
            t.step(
                3000,
                Event::Pause {
                    view,
                    reason: Pause::Hover,
                    active: true,
                },
            );
        }
        t.wake(7000);
        assert_eq!(t.state(adjacent), None);
        assert_eq!(
            t.state(ordinary),
            Some(if mode == Hover::Never {
                State::Retained
            } else {
                State::Visible
            })
        );
        assert_eq!(
            t.state(explicit),
            if mode == Hover::Always {
                Some(State::Visible)
            } else {
                None
            }
        );
        t.step(
            7000,
            Event::Pause {
                view: first,
                reason: Pause::Hover,
                active: false,
            },
        );
        if mode != Hover::Never {
            assert_eq!(t.engine.next_deadline().unwrap().due, 9000);
        }
    }
}

#[test]
fn view_commands_use_current_geometry_and_owner() {
    let mut t = Trace::new();
    let id = t.send(0, 1, None, action_notice(500)).id;
    assert_eq!(t.state(id), Some(State::Waiting));
    let view = t.ack(0, id);
    let expand = || Event::ToggleExpand {
        request: 2,
        target: target(id),
    };
    let actions = || Event::ShowActions {
        request: 3,
        target: target(id),
    };
    reply(&t.step(50, expand()), 2, Err(Error::ActionUnavailable));
    t.step(
        50,
        Event::Expandable {
            view,
            expandable: true,
        },
    );
    let expanded = t.step(100, expand());
    assert!(expanded.contains(&Effect::Expand {
        view,
        expanded: true
    }));
    assert!(t.engine.next_deadline().is_none());
    let collapsed = t.step(400, expand());
    assert!(collapsed.contains(&Effect::Expand {
        view,
        expanded: false
    }));
    assert_eq!(t.engine.next_deadline().unwrap().due, 800);
    assert!(t.step(400, actions()).contains(&Effect::ActionPicker(view)));
    t.step(400, Event::Disconnect(1));
    reply(&t.step(400, actions()), 3, Err(Error::ActionUnavailable));
    t.send(500, 2, Some(id), action_notice(500));
    assert!(
        t.step(
            500,
            Event::Expandable {
                view,
                expandable: true
            }
        )
        .is_empty()
    );
    t.ack(500, id);
    reply(&t.step(500, expand()), 2, Err(Error::ActionUnavailable));
}

#[test]
fn stacking_tags_use_exact_names_and_preserve_protected_same_owner_items() {
    let mut t = Trace::new();
    let tagged = |name: &str, tag: &str, urgency: Urgency, resident: bool| {
        let mut n = notice(urgency, 0);
        n.app_name = name.into();
        n.tag = Some(tag.into());
        n.resident = resident;
        n
    };
    for (name, tag) in [("", "pair"), ("named", "")] {
        let before = t
            .send(0, 1, None, tagged(name, tag, Urgency::Normal, false))
            .id;
        t.send(0, 1, None, tagged(name, tag, Urgency::Normal, false));
        assert!(t.engine.item(before).is_some());
    }
    let old = t
        .send(0, 1, None, tagged("App", "Pair", Urgency::Normal, false))
        .id;
    let critical = t
        .send(0, 1, None, tagged("App", "Pair", Urgency::Critical, false))
        .id;
    // The first critical send supersedes the earlier eligible ordinary item.
    assert!(t.engine.item(old).is_none());
    let resident = t
        .send(0, 1, None, tagged("App", "Pair", Urgency::Normal, true))
        .id;
    let normal = t
        .send(0, 1, None, tagged("App", "Pair", Urgency::Normal, false))
        .id;
    for (name, tag) in [
        ("app", "Pair"),
        ("App", "pair"),
        ("App ", "Pair"),
        ("App", " Pair"),
    ] {
        t.send(0, 1, None, tagged(name, tag, Urgency::Normal, false));
    }
    for id in [critical, resident, normal] {
        assert!(t.engine.item(id).is_some());
    }
    let effects = t.step(
        0,
        send(1, None, tagged("App", "Pair", Urgency::Normal, false)),
    );
    let current = accepted(&effects).id;
    assert_eq!(closed(&effects), [(1, normal, Reason::Superseded)]);
    t.step(
        0,
        Event::Settings(Settings {
            stack_tags: false,
            ..Settings::default()
        }),
    );
    let next = t
        .send(0, 1, None, tagged("App", "Pair", Urgency::Normal, false))
        .id;
    assert_ne!(current, next);
    assert!(t.engine.item(current).is_some());

    t.step(0, Event::Settings(Settings::default()));
    let effects = t.step(
        0,
        send(1, None, tagged("App", "Pair", Urgency::Normal, false)),
    );
    assert_eq!(closed(&effects), [(1, current, Reason::Superseded)]);
    assert!(t.engine.item(next).is_some());
}

#[test]
fn same_output_tag_supersession_inherits_eligible_slot_with_fresh_view() {
    let mut t = Trace::with(Settings {
        max_visible: 1,
        ..Settings::default()
    });
    let mut tagged = notice(Urgency::Normal, 2500);
    tagged.tag = Some("progress".into());
    let first = t.send(0, 1, None, tagged.clone()).id;
    let old_view = t.ack(0, first);
    let queued = t.send(1, 1, None, notice(Urgency::Normal, 0)).id;
    let effects = t.step(2, send(1, None, tagged));
    let next = accepted(&effects);
    assert_ne!(next.id, first);
    assert!(effects.contains(&Effect::Hide(old_view)));
    assert_eq!(closed(&effects), [(1, first, Reason::Superseded)]);
    assert!(t.engine.item(queued).unwrap().view().is_none());
    let view = t.ack(100, next.id);
    assert_eq!(view.revision, next);
    assert_eq!(t.engine.next_deadline().unwrap().due, 2600);
}

#[test]
fn decoded_images_share_live_capacity_without_spending_the_critical_reserve() {
    let mut t = Trace::with(Settings {
        limits: Limits {
            count: 8,
            bytes: 128,
            critical_count: 1,
            critical_bytes: 32,
        },
        ..Settings::default()
    });
    let text = notice(Urgency::Normal, 0).bytes();
    let mut incoming = notice(Urgency::Normal, 0);
    incoming.raw_image_bytes = 99;
    let id = t.send(0, 1, None, incoming).id;
    let view = t.ack(0, id);
    assert_eq!(t.engine.item(id).unwrap().notice().raw_image_bytes, 0);
    let at_limit = 96 - text;
    assert!(
        !t.step(
            1,
            Event::AccountImages {
                view,
                bytes: at_limit + 1
            }
        )
        .contains(&Effect::ImagesAdmitted(view))
    );
    assert!(
        t.step(
            1,
            Event::AccountImages {
                view,
                bytes: at_limit
            }
        )
        .contains(&Effect::ImagesAdmitted(view))
    );

    let urgent = t.send(2, 1, None, notice(Urgency::Critical, 0));
    let urgent = t.ack(2, urgent.id);
    let available = 32 - notice(Urgency::Critical, 0).bytes();
    assert!(
        t.step(
            2,
            Event::AccountImages {
                view: urgent,
                bytes: available
            }
        )
        .contains(&Effect::ImagesAdmitted(urgent))
    );
    assert!(
        !t.step(
            2,
            Event::AccountImages {
                view: urgent,
                bytes: available + 1
            }
        )
        .contains(&Effect::ImagesAdmitted(urgent))
    );

    let mut oversized = notice(Urgency::Normal, 0);
    oversized.adapter_bytes = 97;
    reply(
        &t.step(3, send(1, Some(id), oversized)),
        1,
        Err(Error::LimitsExceeded),
    );
    assert_eq!(t.engine.item(id).unwrap().decoded_image_bytes(), at_limit);
    t.send(4, 1, Some(id), notice(Urgency::Normal, 0));
    assert!(
        t.step(
            4,
            Event::AccountImages {
                view,
                bytes: at_limit
            }
        )
        .is_empty()
    );
    t.close(5, 1, id);
    assert!(
        t.step(
            5,
            Event::AccountImages {
                view,
                bytes: at_limit
            }
        )
        .is_empty()
    );
}

#[test]
fn m11_cancelled_timer_storm_cannot_reactivate_an_idle_deadline() {
    let mut trace = Trace::new();
    let owner = 1;
    let id = trace.send(0, owner, None, notice(Urgency::Normal, 1000)).id;
    trace.ack(0, id);
    let mut obsolete = Vec::new();
    for at in 1..=512 {
        obsolete.push(trace.engine.next_deadline().unwrap());
        let replacement = trace.step(
            at,
            Event::Notify {
                request: 1,
                sender: owner,
                replaces: Some(id),
                notice: notice(Urgency::Normal, 1000),
                wall_timestamp: if at % 2 == 0 { 10 } else { 9_000_000_000 },
            },
        );
        assert_eq!(accepted(&replacement).id, id);
        trace.ack(at, id);
        assert_eq!(trace.engine.next_deadline().unwrap().due, at + 1000);
    }
    trace.step(600, Event::Suspend(true));
    assert!(trace.engine.next_deadline().is_none());
    for stale in obsolete {
        let effects = trace.step(25_000, Event::Wake(stale));
        assert!(effects.is_empty());
    }
    assert_eq!(trace.state(id), Some(State::Visible));
    trace.step(25_000, Event::Suspend(false));
    let active = trace.engine.next_deadline().unwrap();
    assert_eq!(active.due, 25_912);
    assert_eq!(
        closed(&trace.wake(active.due)),
        [(owner, id, Reason::Expired)]
    );
    assert!(trace.engine.next_deadline().is_none());
    assert!(trace.step(40_000, Event::Wake(active)).is_empty());
    println!(
        "M11 DEADLINES: 512 stale wakes, wall-clock jumps, suspend plus delayed dispatch, one expiry, no idle deadline"
    );
}
