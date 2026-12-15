use super::{
    Draw, Input, OUTPUT, Stop, Toast,
    channel::{Inbox, Port},
    id,
};
use crate::diagnostics::Event;
use gio::{DBusCallFlags, DBusConnection, DBusMethodInvocation, prelude::CancellableExt};
use glib::{
    ControlFlow, MainContext, Priority, Source, Variant, thread_guard::ThreadGuard,
    variant::ToVariant,
};
use grelot_config as config;
use grelot_core as core;
use grelot_protocol::{Error as WireError, control::Endpoint, notifications as wire};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const NOT_SUPPORTED: &str = "org.freedesktop.DBus.Error.NotSupported";
const OWNER: &str = match option_env!("GRELOT_CONTROL_OWNER") {
    Some(owner) => owner,
    None => "grelot_development",
};

type Shared = Rc<RefCell<Service>>;
struct Closing {
    destination: String,
    id: core::Id,
    reason: core::Reason,
}
struct Service {
    connection: DBusConnection,
    endpoint: Endpoint,
    context: MainContext,
    engine: core::Engine,
    live_limit: usize,
    stop: Stop,
    owners: BTreeMap<String, core::Sender>,
    next_owner: core::Sender,
    ready: bool,
    frames: Port<Draw>,
    completions: Port<Input>,
    dirty: bool,
    epoch: Arc<AtomicU64>,
    flight: Option<BTreeSet<core::Id>>,
    mapped: BTreeSet<core::Id>,
    closed: VecDeque<Closing>,
    deadline: Option<Source>,
}

fn clock() -> u64 {
    (glib::monotonic_time().max(0) as u64) / 1000
}
fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn call_bus(
    connection: &DBusConnection,
    method: &str,
    body: &Variant,
) -> Result<Variant, glib::Error> {
    connection.call_sync(
        Some(BUS),
        BUS_PATH,
        BUS,
        method,
        Some(body),
        None,
        DBusCallFlags::NO_AUTO_START,
        3000,
        gio::Cancellable::NONE,
    )
}

fn claim(connection: &DBusConnection, name: &str, stop: &Stop) -> Result<(), Event> {
    let result = call_bus(connection, "RequestName", &(name, 4u32).to_variant())
        .map_err(|_| Event::BusUnavailable)?;
    if result.get::<(u32,)>() == Some((1,)) {
        return Ok(());
    }
    if let Some((owner,)) = call_bus(connection, "GetNameOwner", &(name,).to_variant())
        .ok()
        .and_then(|v| v.get::<(String,)>())
    {
        if let Some(owner) = crate::diagnostics::UniqueOwner::new(owner) {
            stop.log.report(Event::NameConflict(owner));
        }
    }
    Err(Event::NamesUnavailable)
}

pub(super) struct Link {
    pub frames: Port<Draw>,
    pub completions: Port<Input>,
    pub events: Inbox<Input>,
    pub epoch: Arc<AtomicU64>,
}

pub(super) fn run(
    context: &MainContext,
    settings: config::Settings,
    slots: usize,
    link: Link,
    stop: Stop,
) -> Result<(), Event> {
    let address = gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|_| Event::BusUnavailable)?;
    let connection = DBusConnection::for_address_sync(
        &address,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )
    .map_err(|_| Event::BusUnavailable)?;
    connection.set_exit_on_close(false);
    let result = serve(context, settings, slots, link, stop.clone(), &connection);
    stop.request();
    flush(context, &connection);
    let _ = connection.close_sync(gio::Cancellable::NONE);
    result
}

fn flush(context: &MainContext, connection: &DBusConnection) {
    if connection.is_closed() {
        return;
    }
    let waiting = glib::MainLoop::new(Some(context), false);
    let cancel = gio::Cancellable::new();
    let timeout = glib::source::timeout_source_new(
        Duration::from_millis(250),
        Some("grelot-flush"),
        Priority::DEFAULT,
        {
            let waiting = waiting.clone();
            let cancel = cancel.clone();
            move || {
                cancel.cancel();
                waiting.quit();
                ControlFlow::Break
            }
        },
    );
    timeout.attach(Some(context));
    connection.flush(Some(&cancel), {
        let waiting = waiting.clone();
        move |_| waiting.quit()
    });
    waiting.run();
    timeout.destroy();
}

fn serve(
    context: &MainContext,
    settings: config::Settings,
    slots: usize,
    link: Link,
    stop: Stop,
    connection: &DBusConnection,
) -> Result<(), Event> {
    let Link {
        frames,
        completions,
        events,
        epoch,
    } = link;
    let endpoint = Endpoint::new(OWNER).map_err(|_| Event::NamesUnavailable)?;
    let control_name = endpoint.name().to_owned();
    let control_path = endpoint.path();
    let standard_info = gio::DBusNodeInfo::for_xml(&wire::introspection())
        .ok()
        .and_then(|node| node.lookup_interface(wire::NAME))
        .ok_or(Event::BusUnavailable)?;
    let control_info = gio::DBusNodeInfo::for_xml(&endpoint.introspection())
        .ok()
        .and_then(|node| node.lookup_interface(&control_name))
        .ok_or(Event::BusUnavailable)?;
    let engine = core::Engine::new(
        lifecycle_settings(&settings),
        core::Outputs {
            active: BTreeMap::from([(
                OUTPUT,
                core::OutputInfo {
                    slots,
                    fullscreen: false,
                },
            )]),
            focused: Some(OUTPUT),
            fallback: Some(OUTPUT),
        },
    );
    let state = Rc::new(RefCell::new(Service {
        connection: connection.clone(),
        endpoint,
        context: context.clone(),
        engine,
        stop: stop.clone(),
        live_limit: settings.limits.max_notifications.min(usize::MAX as u64) as usize,
        owners: BTreeMap::new(),
        next_owner: 1,
        ready: false,
        frames,
        completions,
        dirty: false,
        epoch,
        flight: None,
        mapped: BTreeSet::new(),
        closed: VecDeque::new(),
        deadline: None,
    }));
    let weak = Rc::downgrade(&state);
    let notification_object = connection
        .register_object(wire::PATH, &standard_info)
        .method_call(move |_, sender, _, _, method, body, invocation| {
            if let Some(state) = weak.upgrade() {
                Service::method(&state, sender, method, &body, invocation);
            }
        })
        .build()
        .map_err(|_| Event::BusUnavailable)?;
    let control_object = connection
        .register_object(&control_path, &control_info)
        .method_call(move |_, _, _, _, _, _, invocation| {
            invocation.return_dbus_error(
                NOT_SUPPORTED,
                "Control operations are unavailable in this development build.",
            );
        })
        .build()
        .map_err(|_| Event::BusUnavailable)?;
    let unique = connection.unique_name().ok_or(Event::BusUnavailable)?;
    let weak = Rc::downgrade(&state);
    let names = connection.subscribe_to_signal(
        Some(BUS),
        Some(BUS),
        Some("NameOwnerChanged"),
        Some(BUS_PATH),
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            let Some((name, old, new)) = signal.parameters.get::<(String, String, String)>() else {
                return;
            };
            if (name == wire::NAME || name == control_name) && old == unique && new != unique {
                state.borrow().stop.fail(Event::NameLost);
            } else if name.starts_with(':') && new.is_empty() {
                Service::disconnected(&state, &name);
            }
        },
    );
    let closed = connection.connect_closed({
        let stop = stop.clone();
        move |_, _, _| {
            if !stop.requested() {
                stop.fail(Event::BusUnavailable);
            }
        }
    });
    // The global session bus serializes these two startup requests. Any
    // activation request queued by the bus is dispatched after readiness.
    claim(connection, state.borrow().endpoint.name(), &stop)?;
    claim(connection, wire::NAME, &stop)?;
    state.borrow_mut().ready = true;
    #[cfg(test)]
    tests::schedule_loss(context, &state);
    let weak = Rc::downgrade(&state);
    let incoming = events.attach(context, move |event| {
        if let Some(state) = weak.upgrade() {
            if !state.borrow().stop.requested() {
                Service::input(&state, event);
            }
        }
    });
    if !stop.requested() {
        stop.service.run();
    }
    incoming.destroy();
    if let Some(source) = state.borrow_mut().deadline.take() {
        source.destroy();
    }
    drop(names);
    gio::prelude::ObjectExt::disconnect(connection, closed);
    let _ = connection.unregister_object(notification_object);
    let _ = connection.unregister_object(control_object);
    Ok(())
}

impl Service {
    fn method(
        state: &Shared,
        sender: Option<&str>,
        method: &str,
        body: &Variant,
        invocation: DBusMethodInvocation,
    ) {
        let ready = {
            let s = state.borrow();
            s.ready && !s.stop.requested()
        };
        if !ready {
            invocation.return_dbus_error(NOT_SUPPORTED, "Notification service is unavailable.");
            return;
        }
        let Some(sender) = sender.filter(|name| gio::dbus_is_unique_name(name)) else {
            state.borrow().error(invocation, WireError::AccessDenied);
            return;
        };
        let request = match wire::Request::parse(method, body) {
            Ok(request) => request,
            Err(error) => {
                state.borrow().error(invocation, error);
                return;
            }
        };
        match request {
            wire::Request::GetCapabilities => {
                invocation.return_value(Some(
                    &wire::Reply::Capabilities(vec!["body".into()]).encode(),
                ));
            }
            wire::Request::GetServerInformation => {
                invocation.return_value(Some(&wire::Reply::server_information().encode()));
            }
            wire::Request::CloseNotification(raw) => {
                let Some(id) = core::Id::new(raw) else {
                    state.borrow().error(invocation, WireError::UnknownClose);
                    return;
                };
                let owner = state.borrow().owners.get(sender).copied().unwrap_or(0);
                Self::transition(
                    state,
                    core::Event::Close {
                        request: 0,
                        sender: owner,
                        id,
                    },
                    Some(invocation),
                );
            }
            wire::Request::Notify(n) => {
                let mut service = state.borrow_mut();
                let replaces = core::Id::new(n.replaces_id);
                // While X11 is stalled, terminal replies remain ordered. Keep
                // the outstanding close records within the live ID budget.
                if replaces.is_none()
                    && !service.closed.is_empty()
                    && service.engine.items().count() + service.closed.len() >= service.live_limit
                {
                    service.stop.log.report(Event::CapacityWarning);
                    service.error(invocation, WireError::LimitsExceeded);
                    return;
                }
                let cached = service.owners.get(sender).copied();
                let owner = cached.unwrap_or(service.next_owner);
                let notice = notice(*n);
                let result = service.engine.step(
                    clock(),
                    core::Event::Notify {
                        request: 0,
                        sender: owner,
                        replaces,
                        notice,
                        wall_timestamp: timestamp(),
                    },
                );
                if cached.is_none()
                    && result
                        .iter()
                        .any(|e| matches!(e, core::Effect::Reply(_, Ok(core::Reply::Accepted(_)))))
                {
                    service.owners.insert(sender.into(), owner);
                    service.next_owner = owner.checked_add(1).expect("sender serial exhausted");
                }
                drop(service);
                Self::consume(state, result, Some(invocation));
                Self::drive(state);
            }
        }
    }

    fn error(&self, invocation: DBusMethodInvocation, error: WireError) {
        if let Some(text) = error.message() {
            invocation.return_dbus_error(&error.name(&self.endpoint), text);
        } else {
            let call = invocation.message();
            if !call
                .flags()
                .contains(gio::DBusMessageFlags::NO_REPLY_EXPECTED)
            {
                let message = error.reply(&self.endpoint, &call);
                if self
                    .connection
                    .send_message(&message, gio::DBusSendMessageFlags::NONE)
                    .is_err()
                {
                    self.stop.fail(Event::BusUnavailable);
                }
            }
        }
    }

    fn disconnected(state: &Shared, name: &str) {
        let mut service = state.borrow_mut();
        let owner = service.owners.remove(name);
        service.closed.retain(|pending| pending.destination != name);
        drop(service);
        if let Some(owner) = owner {
            Self::transition(state, core::Event::Disconnect(owner), None);
        } else {
            Self::drive(state);
        }
    }

    fn input(state: &Shared, input: Input) {
        match input {
            Input::Drawn(views) => {
                {
                    let mut s = state.borrow_mut();
                    s.mapped = views.iter().map(|view| id(*view)).collect();
                    s.flight = None;
                }
                for view in views {
                    let output = state
                        .borrow_mut()
                        .engine
                        .step(clock(), core::Event::Presented(view));
                    Self::consume(state, output, None);
                }
                Self::drive(state);
            }
            Input::Dismiss(view) => Self::transition(state, core::Event::DismissView(view), None),
        }
    }

    fn transition(state: &Shared, event: core::Event, invocation: Option<DBusMethodInvocation>) {
        let effects = state.borrow_mut().engine.step(clock(), event);
        Self::consume(state, effects, invocation);
        Self::drive(state);
    }

    fn consume(
        state: &Shared,
        effects: Vec<core::Effect>,
        mut invocation: Option<DBusMethodInvocation>,
    ) {
        for effect in effects {
            match effect {
                core::Effect::Reply(_, reply) => {
                    let Some(invocation) = invocation.take() else {
                        continue;
                    };
                    match reply {
                        Ok(core::Reply::Accepted(revision)) => invocation
                            .return_value(Some(&wire::Reply::Id(revision.id.get()).encode())),
                        Ok(core::Reply::Done) => invocation.return_value(None),
                        Err(error) => state.borrow().error(invocation, wire_error(error)),
                        Ok(_) => invocation.return_dbus_error(
                            NOT_SUPPORTED,
                            "Control operations are unavailable.",
                        ),
                    }
                }
                core::Effect::Closed {
                    recipient,
                    id,
                    reason,
                } => {
                    let mut s = state.borrow_mut();
                    let destination = s
                        .owners
                        .iter()
                        .find(|(_, owner)| **owner == recipient)
                        .map(|(name, _)| name.clone());
                    if let Some(destination) = destination {
                        s.closed.push_back(Closing {
                            destination,
                            id,
                            reason,
                        });
                    }
                }
                core::Effect::Show { .. }
                | core::Effect::Hide(_)
                | core::Effect::Restack { .. } => {
                    let mut s = state.borrow_mut();
                    s.epoch.fetch_add(1, Ordering::AcqRel);
                    s.dirty = true;
                }
                core::Effect::Deadline(next) => Self::deadline(state, next),
                core::Effect::CapacityWarning => {
                    state.borrow().stop.log.report(Event::CapacityWarning)
                }
                // M04 delivers text. Media, audio, control and persistence
                // effects become operational in their own milestones.
                _ => {}
            }
        }
    }

    fn drive(state: &Shared) {
        let mut s = state.borrow_mut();
        if s.stop.requested() {
            return;
        }
        while let Some(closed) = s.closed.front() {
            if s.mapped.contains(&closed.id)
                || s.flight
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&closed.id))
            {
                break;
            }
            let closed = s.closed.pop_front().unwrap();
            let reason = match closed.reason {
                core::Reason::Expired => wire::Reason::Expired,
                core::Reason::Dismissed => wire::Reason::Dismissed,
                core::Reason::Client => wire::Reason::Closed,
                core::Reason::Superseded => wire::Reason::Undefined,
            };
            let (member, body) = wire::Signal::NotificationClosed(closed.id.get(), reason).encode();
            if s.connection
                .emit_signal(
                    Some(&closed.destination),
                    wire::PATH,
                    wire::NAME,
                    member,
                    Some(&body),
                )
                .is_err()
            {
                s.stop.fail(Event::BusUnavailable);
                return;
            }
        }
        let live_owners: BTreeSet<_> = s.engine.items().filter_map(core::Item::owner).collect();
        s.owners.retain(|_, owner| live_owners.contains(owner));

        if !s.dirty || s.flight.is_some() {
            return;
        }
        let Some(reply) = s.completions.reserve(true) else {
            return;
        };
        let Some(frame) = s.frames.reserve(false) else {
            return;
        };
        let toasts: Vec<_> = s
            .engine
            .stack(OUTPUT)
            .iter()
            .map(|&view| {
                let item = s.engine.item(id(view)).unwrap();
                let n = item.notice();
                Toast {
                    view,
                    lifetime: item.arrival(),
                    app: display_text(&n.app_name),
                    summary: display_text(&n.summary),
                    body: display_text(&n.body),
                }
            })
            .collect();
        s.flight = Some(toasts.iter().map(|t| id(t.view)).collect());
        s.dirty = false;
        if !frame.send(Draw {
            toasts,
            epoch: s.epoch.load(Ordering::Acquire),
            reply,
        }) {
            s.stop.fail(Event::ChannelFailure);
        }
    }

    fn deadline(state: &Shared, next: Option<core::Deadline>) {
        let mut s = state.borrow_mut();
        if let Some(source) = s.deadline.take() {
            source.destroy();
        }
        let Some(deadline) = next else {
            return;
        };
        let weak = ThreadGuard::new(Rc::downgrade(state));
        let duration = Duration::from_millis(
            deadline
                .due
                .saturating_sub(clock())
                .min(u64::from(u32::MAX)),
        );
        let source = glib::source::timeout_source_new(
            duration,
            Some("grelot-deadline"),
            Priority::DEFAULT,
            move || {
                if let Some(state) = weak.get_ref().upgrade() {
                    state.borrow_mut().deadline.take();
                    if !state.borrow().stop.requested() {
                        Self::transition(&state, core::Event::Wake(deadline), None);
                    }
                }
                ControlFlow::Break
            },
        );
        source.attach(Some(&s.context));
        s.deadline = Some(source);
    }
}

fn display_text(text: &str) -> String {
    // Limit presentation snapshots separately from retained notification bytes.
    let mut end = text.len().min(16 * 1024);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn notice(n: wire::Notification) -> core::Notice {
    let tag = n.hints.stack_tag().map(str::to_owned);
    let urgency = match n.hints.urgency() {
        wire::Urgency::Low => core::Urgency::Low,
        wire::Urgency::Normal => core::Urgency::Normal,
        wire::Urgency::Critical => core::Urgency::Critical,
    };
    core::Notice {
        app_name: n.app_name,
        summary: n.summary,
        body: n.body,
        category: n.hints.category,
        tag,
        actions: Vec::new(),
        urgency,
        resident: n.hints.resident.unwrap_or(false),
        transient: n.hints.transient.unwrap_or(false),
        timeout: n.expire_timeout,
        output: OUTPUT,
        image: None,
        adapter_bytes: 0,
    }
}

fn lifecycle_settings(s: &config::Settings) -> core::Settings {
    core::Settings {
        default_timeout: s.behavior.default_timeout_ms as u32,
        critical_respect_timeout: s.behavior.critical_respect_timeout,
        stack_tags: s.compatibility.stack_tags,
        max_visible: s.behavior.max_visible as usize,
        stack: match s.layout.stack_order {
            config::Order::Oldest => core::Stack::OldestFirst,
            config::Order::Newest => core::Stack::NewestFirst,
            config::Order::Urgency => core::Stack::UrgencyFirst,
        },
        limits: core::Limits {
            count: s.limits.max_notifications.min(u64::from(u32::MAX)) as u32,
            critical_count: s
                .limits
                .reserved_critical_notifications
                .min(u64::from(u32::MAX)) as u32,
            bytes: s.limits.max_payload_memory_mib.saturating_mul(1 << 20),
            critical_bytes: s
                .limits
                .reserved_critical_memory_mib
                .saturating_mul(1 << 20),
        },
        ..core::Settings::default()
    }
}

fn wire_error(error: core::Error) -> WireError {
    match error {
        core::Error::UnknownClose => WireError::UnknownClose,
        core::Error::StaleReplacement => WireError::StaleReplacement,
        core::Error::AccessDenied => WireError::AccessDenied,
        core::Error::LimitsExceeded => WireError::LimitsExceeded,
        _ => WireError::InvalidArgs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io, sync::atomic::AtomicU8};
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt},
    };

    static INJECT: AtomicU8 = AtomicU8::new(0);
    static VERIFIED: AtomicU8 = AtomicU8::new(0);

    pub(super) fn schedule_loss(ctx: &MainContext, state: &Shared) {
        let target = INJECT.swap(0, Ordering::AcqRel);
        if target == 0 {
            return;
        }
        let (bus, stop, name) = {
            let s = state.borrow();
            let name = if target == 1 {
                wire::NAME
            } else {
                s.endpoint.name()
            };
            (s.connection.clone(), s.stop.clone(), name.to_owned())
        };
        let completions = state.borrow().completions.clone();
        let stale = core::View {
            revision: core::Revision {
                id: core::Id::new(1).unwrap(),
                serial: 0,
            },
            generation: 0,
        };
        // Fill the service inbox while the real connection owns both names.
        for _ in 0..224 {
            assert!(
                completions
                    .reserve(false)
                    .unwrap()
                    .send(Input::Dismiss(stale))
            );
        }
        assert!(completions.reserve(false).is_none());
        let completion = completions.reserve(true).unwrap();
        for _ in 0..31 {
            assert!(
                completions
                    .reserve(true)
                    .unwrap()
                    .send(Input::Dismiss(stale))
            );
        }
        assert!(completions.reserve(true).is_none());
        assert!(completion.send(Input::Dismiss(stale)));
        assert_eq!(completions.occupied(), 256);
        let weak = Rc::downgrade(state);
        ctx.spawn_local(async move {
            let exercise = async {
                for _ in 0..200 {
                    if completions.occupied() == 0 {
                        break;
                    }
                    glib::timeout_future(Duration::from_millis(5)).await;
                }
                if completions.occupied() != 0 {
                    return None;
                }
                println!("CONNECTED_INBOX saturation=256 reserve=32 drained=true");
                let (method, params) = wire::Request::Notify(Box::new(wire::Notification {
                    summary: "Scheduler fault fixture".into(),
                    expire_timeout: -1,
                    ..Default::default()
                }))
                .encode();
                let notified = bus
                    .call_future(
                        Some(wire::NAME),
                        wire::PATH,
                        wire::NAME,
                        method,
                        Some(&params),
                        None,
                        DBusCallFlags::NO_AUTO_START,
                        1000,
                    )
                    .await
                    .ok()?;
                let (id,) = notified.get::<(u32,)>()?;
                let id = core::Id::new(id)?;
                let mut confirmed = false;
                for _ in 0..200 {
                    let state = weak.upgrade()?;
                    {
                        let s = state.borrow();
                        confirmed |= s.deadline.is_some() && s.mapped.contains(&id);
                        if confirmed
                            && s.deadline.is_none()
                            && s.mapped.is_empty()
                            && s.engine.item(id)?.state() == core::State::Retained
                        {
                            break;
                        }
                    }
                    glib::timeout_future(Duration::from_millis(10)).await;
                }
                {
                    let state = weak.upgrade()?;
                    let s = state.borrow();
                    if !confirmed || s.deadline.is_some() || !s.mapped.is_empty() {
                        return None;
                    }
                }
                let (method, params) = wire::Request::Notify(Box::new(wire::Notification {
                    replaces_id: id.get(),
                    summary: "Name loss fixture".into(),
                    expire_timeout: 0,
                    ..Default::default()
                }))
                .encode();
                bus.call_future(
                    Some(wire::NAME),
                    wire::PATH,
                    wire::NAME,
                    method,
                    Some(&params),
                    None,
                    DBusCallFlags::NO_AUTO_START,
                    1000,
                )
                .await
                .ok()?;
                for _ in 0..200 {
                    let state = weak.upgrade()?;
                    if state.borrow().mapped.contains(&id) {
                        VERIFIED.store(target, Ordering::Release);
                        bus.call_future(
                            Some(BUS),
                            BUS_PATH,
                            BUS,
                            "ReleaseName",
                            Some(&(name.as_str(),).to_variant()),
                            None,
                            DBusCallFlags::NO_AUTO_START,
                            1000,
                        )
                        .await
                        .ok()?;
                        return Some(());
                    }
                    glib::timeout_future(Duration::from_millis(10)).await;
                }
                None
            };
            if exercise.await.is_none() {
                VERIFIED.store(0, Ordering::Release);
                stop.fail(Event::NamesUnavailable);
            }
        });
    }

    #[test]
    #[ignore = "runs inside the isolated session bus and X11 fixture"]
    fn owned_name_loss_closes_windows_and_disarms_idle_deadline() {
        for target in [1, 2] {
            INJECT.store(target, Ordering::Release);
            VERIFIED.store(0, Ordering::Release);
            let mut config = config::builtins().settings;
            config.behavior.default_timeout_ms = 240;
            let writer = crate::diagnostics::Writer::start(io::sink(), false);
            assert!(!crate::runtime::run(config, writer.sink.clone()));
            writer.shutdown();
            assert_eq!(VERIFIED.load(Ordering::Acquire), target);
            let connection =
                gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
            let endpoint = Endpoint::new(OWNER).unwrap();
            for name in [wire::NAME, endpoint.name()] {
                let owner = call_bus(&connection, "NameHasOwner", &(name,).to_variant()).unwrap();
                assert_eq!(owner.get::<(bool,)>(), Some((false,)));
            }
            let (x, index) = x11rb::connect(None).unwrap();
            let tree = x
                .query_tree(x.setup().roots[index].root)
                .unwrap()
                .reply()
                .unwrap();
            for window in tree.children {
                let value = x
                    .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 32)
                    .unwrap()
                    .reply();
                assert!(!value.is_ok_and(|property| property.value == b"Grelot"));
            }
            println!(
                "NAME_LOSS target={target} both_names_released=true windows_removed=true deadline_disarmed=true"
            );
        }
    }
}
