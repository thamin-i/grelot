use super::*;
use grelot_protocol::control::{HoldId, Reply, Request, Scope, Status, StatusChanged, Target};
use std::io::Read;

pub(super) fn authorize(
    state: &Shared,
    sender: Option<&str>,
    method: &str,
    body: Variant,
    invocation: DBusMethodInvocation,
) {
    let Some(sender) = sender.filter(|sender| gio::dbus_is_unique_name(sender)) else {
        state.borrow().error(invocation, WireError::AccessDenied);
        return;
    };
    let connection = {
        let mut service = state.borrow_mut();
        if !service.ready || service.stop.requested() || service.authorizing >= 32 {
            service.error(invocation, WireError::AccessDenied);
            return;
        }
        service.authorizing += 1;
        service.connection.clone()
    };
    let weak = Rc::downgrade(state);
    let method = method.to_owned();
    connection.call(
        Some(BUS),
        BUS_PATH,
        BUS,
        "GetConnectionUnixUser",
        Some(&(sender,).to_variant()),
        None,
        DBusCallFlags::NO_AUTO_START,
        1500,
        gio::Cancellable::NONE,
        move |reply| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            let mut service = state.borrow_mut();
            service.authorizing -= 1;
            if !service.ready
                || service.stop.requested()
                || !verified_uid(reply.ok().as_ref(), unix_uid())
            {
                service.error(invocation, WireError::AccessDenied);
                return;
            }
            drop(service);
            match Request::parse(&method, &body) {
                Ok(request) => dispatch(&state, request, invocation),
                Err(error) => state.borrow().error(invocation, error),
            }
        },
    );
}

fn dispatch(state: &Shared, request: Request, invocation: DBusMethodInvocation) {
    if request == Request::GetStatus {
        let mut s = state.borrow_mut();
        publish(&mut s);
        invocation.return_value(Some(&Reply::Status(s.status.clone()).encode()));
        return;
    }
    if matches!(
        request,
        Request::Lock | Request::LockWithId(_) | Request::CheckHold(_) | Request::Unlock(_)
    ) {
        dispatch_hold(state, request, invocation);
        return;
    }
    let mut s = state.borrow_mut();
    if request == Request::Reload {
        if let Err(call) = s.reload.request(invocation) {
            s.error(call, WireError::ActionUnavailable);
        }
        drop(s);
        Service::drive(state);
        return;
    }
    if request == Request::PurgePending {
        s.purge(invocation);
        return;
    }
    let event = match translate(&s, request) {
        Ok(Some(event)) => event,
        Ok(None) => {
            invocation.return_dbus_error(NOT_SUPPORTED, "This operation is unavailable.");
            return;
        }
        Err(error) => {
            s.error(invocation, error);
            return;
        }
    };
    let is_focus = matches!(
        event,
        core::Event::Focus { .. } | core::Event::Navigate { .. } | core::Event::ShowActions { .. }
    );
    let opens_pending = matches!(event, core::Event::OpenPending { .. });
    let effects = s.engine.step(clock(), event);
    let generation = is_focus
        .then(|| {
            effects.iter().find_map(|effect| match effect {
                core::Effect::Selection {
                    view: Some(_),
                    generation,
                    ..
                } => Some(*generation),
                _ => None,
            })
        })
        .flatten();
    if let Some(generation) = generation {
        if let Some((_, old)) = s.focus_call.replace((generation, invocation)) {
            s.error(old, WireError::ActionUnavailable);
        }
        drop(s);
        Service::consume(state, effects, None);
        Service::drive(state);
        return;
    }
    if opens_pending
        && effects
            .iter()
            .any(|e| matches!(e, core::Effect::Reply(_, Ok(core::Reply::Done))))
    {
        if let Some(old) = s.pending_call.replace(invocation) {
            s.error(old, WireError::ActionUnavailable);
        }
        s.pending_dirty = true;
        s.present_pending = true;
        drop(s);
        Service::consume(state, effects, None);
        Service::drive(state);
        return;
    }
    drop(s);
    Service::consume(state, effects, Some(invocation));
    Service::drive(state);
}

fn dispatch_hold(state: &Shared, operation: Request, invocation: DBusMethodInvocation) {
    use grelot_core::Event as E;
    let mut s = state.borrow_mut();
    s.hold_serial = s
        .hold_serial
        .checked_add(1)
        .expect("hold request sequence exhausted");
    let request = s.hold_serial;
    let acquiring = matches!(operation, Request::Lock | Request::LockWithId(_));
    if acquiring && s.hold_calls.len() >= 32 {
        s.error(invocation, WireError::ActionUnavailable);
        return;
    }
    let event = match operation {
        Request::Lock => {
            let mut random = [0; 16];
            if s.hold_ids.read_exact(&mut random).is_err() {
                s.error(invocation, WireError::ActionUnavailable);
                return;
            }
            use std::fmt::Write;
            let mut hold = String::with_capacity(32);
            for byte in random {
                let _ = write!(hold, "{byte:02x}");
            }
            let hold = HoldId::new(hold).expect("hex identifier");
            E::Acquire {
                request,
                hold: hold.as_str().into(),
            }
        }
        Request::LockWithId(hold) => E::Acquire {
            request,
            hold: hold.as_str().into(),
        },
        Request::CheckHold(hold) => E::CheckHold {
            request,
            hold: hold.as_str().into(),
        },
        Request::Unlock(hold) => E::Release {
            request,
            hold: hold.as_str().into(),
        },
        _ => unreachable!(),
    };
    s.hold_calls.insert(request, invocation);
    drop(s);
    Service::transition(state, event, None);
}

fn translate(s: &Service, request: Request) -> Result<Option<core::Event>, WireError> {
    use grelot_core::{Event as E, Navigation as N};
    let scope = |scope: Scope| -> Result<Option<core::Output>, WireError> {
        if s.engine.locked() {
            return Err(WireError::Locked);
        }
        scope
            .output
            .map(|output| {
                s.desktop
                    .monitors
                    .iter()
                    .find(|monitor| monitor.names.contains(&output))
                    .map(|monitor| monitor.id)
                    .ok_or(WireError::UnknownOutput)
            })
            .transpose()
    };
    let target = |target: Target| -> Result<core::Target, WireError> {
        Ok(core::Target {
            id: target.id.and_then(|id| core::Id::new(id.get())),
            output: scope(target.scope)?,
        })
    };
    let request_id = 0;
    Ok(Some(match request {
        Request::Focus(t) => E::Focus {
            request: request_id,
            target: target(t)?,
        },
        Request::Dismiss(t) => E::Dismiss {
            request: request_id,
            target: target(t)?,
        },
        Request::InvokeDefault(t) => E::Invoke {
            request: request_id,
            target: target(t)?,
            token: None,
        },
        Request::ShowActions(t) => E::ShowActions {
            request: request_id,
            target: target(t)?,
        },
        Request::ToggleExpand(t) => E::ToggleExpand {
            request: request_id,
            target: target(t)?,
        },
        Request::Next(t) => E::Navigate {
            request: request_id,
            output: scope(t)?,
            direction: N::Next,
        },
        Request::Previous(t) => E::Navigate {
            request: request_id,
            output: scope(t)?,
            direction: N::Previous,
        },
        Request::DismissAll(t) => E::DismissAll {
            request: request_id,
            output: scope(t)?,
        },
        Request::OpenPending => E::OpenPending {
            request: request_id,
        },
        _ => return Ok(None),
    }))
}

pub(super) fn publish(s: &mut Service) {
    let mut value = Status {
        revision: s.status.revision,
        locked: s.engine.locked(),
        pending_open: s.engine.pending_open(),
        visible_count: 0,
        waiting_count: 0,
        retained_count: 0,
        pending_count: (s.engine.pending().count() + s.engine.recovered().count()) as u64,
        restart_pending: s.restart_pending,
    };
    for item in s.engine.items() {
        let count = match item.state() {
            core::State::Visible => &mut value.visible_count,
            core::State::Waiting => &mut value.waiting_count,
            core::State::Retained => &mut value.retained_count,
        };
        *count += 1;
    }
    if value == s.status {
        return;
    }
    value.revision = value
        .revision
        .checked_add(1)
        .expect("status revision exhausted");
    let (signal, body) = StatusChanged(value.revision).encode();
    s.status = value;
    if s.connection
        .emit_signal(
            None,
            &s.endpoint.path(),
            s.endpoint.name(),
            signal,
            Some(&body),
        )
        .is_err()
    {
        s.stop.fail(Event::BusUnavailable);
    }
}

#[allow(unsafe_code)]
fn unix_uid() -> u32 {
    // SAFETY: getuid has no arguments or preconditions.
    unsafe { libc::getuid() }
}

fn verified_uid(reply: Option<&Variant>, user: u32) -> bool {
    reply
        .filter(|reply| reply.is::<(u32,)>())
        .and_then(|reply| reply.get::<(u32,)>())
        == Some((user,))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caller_credentials_require_the_exact_unix_uid_tuple() {
        assert!(verified_uid(Some(&(1000_u32,).to_variant()), 1000));
        assert!(!verified_uid(Some(&(1001_u32,).to_variant()), 1000));
        assert!(!verified_uid(Some(&(1000_u64,).to_variant()), 1000));
        assert!(!verified_uid(Some(&(1000_u32, true).to_variant()), 1000));
        assert!(!verified_uid(None, 1000));
    }
}
