#[path = "control.rs"]
mod control;
use super::interaction::{Command, PendingRow, PendingTarget, Recovery};
use super::{
    Decoration, Draw, Input, Stop, Toast,
    channel::{Inbox, Port},
    content,
    geometry::Desktop,
    i3, id, logind, media, reload,
};
use crate::{diagnostics::Event, storage};
use gio::{DBusCallFlags, DBusConnection, DBusMethodInvocation, prelude::CancellableExt};
use glib::{
    ControlFlow, MainContext, Priority, Source, Variant, thread_guard::ThreadGuard,
    variant::ToVariant,
};
use grelot_config as config;
use grelot_core as core;
use grelot_protocol::{
    Error as WireError,
    control::{self as wire_control, Endpoint},
    notifications as wire,
};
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
    stop: Stop,
    owners: BTreeMap<String, core::Sender>,
    next_owner: core::Sender,
    ready: bool,
    frames: Port<Draw>,
    ui: Port<(u64, Command)>,
    authorizing: usize,
    status: grelot_protocol::control::Status,
    hold_calls: BTreeMap<core::Request, DBusMethodInvocation>,
    hold_serial: core::Request,
    hold_ids: std::fs::File,
    safety: Port<Input>,
    focus_call: Option<(u64, DBusMethodInvocation)>,
    pending_call: Option<DBusMethodInvocation>,
    pending_dirty: bool,
    storage: storage::Worker,
    saves: BTreeMap<u64, (u64, core::Job)>,
    storage_generation: u64,
    purge: Option<Purge>,
    purge_waiting: Option<(DBusMethodInvocation, u64)>,
    recovery_after: core::Row,
    recovering: bool,
    recovery_hidden: bool,
    recovery_mode: config::RecoveryMode,
    pending_flight: Option<BTreeSet<core::Id>>,
    pending_mapped: BTreeSet<core::Id>,
    pending_visible: Option<u64>,
    present_pending: bool,
    capacity_at: Option<u64>,
    completions: Port<Input>,
    dirty: bool,
    epoch: Arc<AtomicU64>,
    selection_epoch: Arc<AtomicU64>,
    presentation_epoch: Arc<AtomicU64>,
    flight: Option<BTreeSet<core::Id>>,
    mapped: BTreeSet<core::Id>,
    closed: VecDeque<Closing>,
    armed: Option<(u64, Source)>,
    lifecycle_deadline: Option<core::Deadline>,
    reload: reload::Reload,
    watch_changed: Rc<dyn Fn(u64)>,
    valid_config: bool,
    restart_pending: Option<wire_control::IconChange>,
    config_generation: u64,
    ui_settings: Option<UiSettings>,
    content_generation: u64,
    settings: Arc<config::Settings>,
    desktop: Desktop,
    fullscreen: BTreeSet<core::Output>,
    i3: Option<i3::Watcher>,
    i3_rules: Vec<i3::Rule>,
    fit: BTreeMap<core::Output, usize>,
    decorations: BTreeMap<core::Revision, Decoration>,
    parsed: BTreeMap<core::Revision, Arc<content::Content>>,
    parsing: BTreeSet<core::Revision>,
    parse_work: std::sync::mpsc::SyncSender<ParseJob>,
    media: media::Runtime,
    launches: BTreeMap<core::Id, (core::View, gio::Cancellable)>,
}

struct Purge {
    call: DBusMethodInvocation,
    cleared: super::channel::Permit<Input>,
}
struct UiSettings {
    generation: u64,
    reply: Option<(DBusMethodInvocation, wire_control::Reload)>,
}

struct ParseJob {
    revision: core::Revision,
    text: String,
    truncated: bool,
    detect: bool,
    generation: u64,
    reply: super::channel::Permit<Input>,
}
fn content_worker() -> std::sync::mpsc::SyncSender<ParseJob> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<ParseJob>(16);
    std::thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            let model = content::parse(&job.text, job.truncated, job.detect);
            if !job.reply.send(Input::Parsed {
                revision: job.revision,
                generation: job.generation,
                content: Arc::new(model),
            }) {
                break;
            }
        }
    });
    tx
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
    pub ui: Port<(u64, Command)>,
    pub completions: Port<Input>,
    pub events: Inbox<Input>,
    pub safety: Port<Input>,
    pub safety_events: Inbox<Input>,
    pub epoch: Arc<AtomicU64>,
    pub selection_epoch: Arc<AtomicU64>,
    pub presentation_epoch: Arc<AtomicU64>,
}

pub(super) fn run(
    context: &MainContext,
    settings: Arc<config::Settings>,
    valid_config: bool,
    desktop: Desktop,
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
    let result = serve(
        context,
        settings,
        valid_config,
        desktop,
        link,
        stop.clone(),
        &connection,
    );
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
    settings: Arc<config::Settings>,
    valid_config: bool,
    desktop: Desktop,
    link: Link,
    stop: Stop,
    connection: &DBusConnection,
) -> Result<(), Event> {
    let Link {
        frames,
        ui,
        completions,
        events,
        safety,
        safety_events,
        epoch,
        selection_epoch,
        presentation_epoch,
    } = link;
    let endpoint = Endpoint::configured().map_err(|_| Event::NamesUnavailable)?;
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
    let fit = BTreeMap::new();
    let fullscreen = desktop.fullscreen.clone();
    let hold_ids = std::fs::File::open("/dev/urandom").map_err(|_| Event::BusUnavailable)?;
    let engine = core::Engine::new(
        lifecycle_settings(&settings),
        desktop.outputs(&fit, settings.behavior.max_visible as usize),
    );
    let parse_work = content_worker();
    let media = media::Runtime::new(&settings, stop.log.clone());
    let policy = storage::Policy::from_settings(&settings, valid_config);
    let storage = storage::Worker::spawn(
        config::current_state(),
        |input| content::parse(input, false, false).saved_body,
        stop.log.clone(),
        {
            let stop = stop.clone();
            let port = completions.clone();
            move |result| {
                while !stop.requested() {
                    if let Some(reply) = port.reserve(true) {
                        reply.send(Input::Storage(result));
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        },
    );
    let reload = reload::Reload::new(
        config::current_config(),
        completions.clone(),
        stop.log.clone(),
    );
    let state = Rc::new_cyclic(|weak: &std::rc::Weak<RefCell<Service>>| {
        let watch_changed: Rc<dyn Fn(u64)> = {
            let weak = weak.clone();
            Rc::new(move |watch_generation| {
                if let Some(state) = weak.upgrade() {
                    let mut s = state.borrow_mut();
                    let callback = s.watch_changed.clone();
                    s.reload.monitor_event(watch_generation, clock(), &callback);
                    drop(s);
                    Service::drive(&state);
                }
            })
        };
        RefCell::new(Service {
            connection: connection.clone(),
            endpoint,
            context: context.clone(),
            engine,
            stop: stop.clone(),
            owners: BTreeMap::new(),
            next_owner: 1,
            ready: false,
            frames,
            ui,
            authorizing: 0,
            status: Default::default(),
            hold_calls: BTreeMap::new(),
            hold_serial: 0,
            hold_ids,
            safety,
            focus_call: None,
            pending_call: None,
            pending_dirty: false,
            storage,
            saves: BTreeMap::new(),
            storage_generation: 0,
            purge: None,
            purge_waiting: None,
            recovery_after: 0,
            recovering: policy.saving,
            recovery_hidden: false,
            recovery_mode: settings.pending.recovery,
            pending_flight: None,
            pending_mapped: BTreeSet::new(),
            pending_visible: None,
            present_pending: false,
            capacity_at: None,
            completions,
            dirty: false,
            epoch,
            selection_epoch,
            presentation_epoch,
            flight: None,
            mapped: BTreeSet::new(),
            closed: VecDeque::new(),
            armed: None,
            lifecycle_deadline: None,
            reload,
            watch_changed,
            valid_config,
            restart_pending: None,
            config_generation: 0,
            ui_settings: None,
            content_generation: 0,
            settings,
            desktop,
            fullscreen,
            i3: None,
            i3_rules: Vec::new(),
            fit,
            decorations: BTreeMap::new(),
            parsed: BTreeMap::new(),
            parsing: BTreeSet::new(),
            parse_work,
            media,
            launches: BTreeMap::new(),
        })
    });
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
    let weak = Rc::downgrade(&state);
    let control_object = connection
        .register_object(&control_path, &control_info)
        .method_call(move |_, sender, _, _, method, body, invocation| {
            if let Some(state) = weak.upgrade() {
                control::authorize(&state, sender, method, body, invocation);
            }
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
    let safety_incoming = safety_events.attach(context, {
        let weak = Rc::downgrade(&state);
        move |event| {
            if let Some(state) = weak.upgrade() {
                Service::input(&state, event);
            }
        }
    });
    let logind = logind::watch(context, {
        let weak = Rc::downgrade(&state);
        move |locked| {
            if let Some(state) = weak.upgrade() {
                Service::transition(&state, core::Event::AutomaticLock(locked), None);
            }
        }
    });
    // Claim only after the bounded initial lock probe. Clients queued by
    // activation are dispatched after readiness and inherit that state.
    let startup = (|| {
        claim(connection, state.borrow().endpoint.name(), &stop)?;
        claim(connection, wire::NAME, &stop)?;
        let mut service = state.borrow_mut();
        let mut watcher = i3::Watcher::new(service.completions.clone(), stop.clone());
        watcher.set_path(service.desktop.i3_socket.clone());
        service.i3 = Some(watcher);
        service.storage.configure(policy, true);
        service.ready = true;
        let settings = service.settings.clone();
        let callback = service.watch_changed.clone();
        service
            .reload
            .settings(&settings.config, clock(), &callback);
        drop(service);
        Service::drive(&state);
        Ok(())
    })();
    if startup.is_ok() {
        #[cfg(test)]
        tests::schedule_loss(context, &state);
    }
    let weak = Rc::downgrade(&state);
    let incoming = events.attach(context, move |event| {
        if let Some(state) = weak.upgrade() {
            if !state.borrow().stop.requested() {
                Service::input(&state, event);
            }
        }
    });
    if startup.is_ok() && !stop.requested() {
        stop.service.run();
    }
    drop(logind);
    incoming.destroy();
    safety_incoming.destroy();
    for (_, cancel) in state.borrow().launches.values() {
        cancel.cancel();
    }
    if let Some((_, source)) = state.borrow_mut().armed.take() {
        source.destroy();
    }
    drop(names);
    gio::prelude::ObjectExt::disconnect(connection, closed);
    let _ = connection.unregister_object(notification_object);
    let _ = connection.unregister_object(control_object);
    startup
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
                let icon = match state.borrow().settings.behavior.icon_mode {
                    config::IconMode::Multi => "icon-multi",
                    config::IconMode::Static => "icon-static",
                };
                let names = [
                    "actions",
                    "action-icons",
                    "body",
                    "body-markup",
                    "body-hyperlinks",
                    "body-images",
                    "sound",
                    "persistence",
                    icon,
                ];
                invocation.return_value(Some(
                    &wire::Reply::Capabilities(names.map(String::from).into()).encode(),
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
            wire::Request::Notify(mut n) => {
                let mut service = state.borrow_mut();
                let replaces = core::Id::new(n.replaces_id);
                // While X11 is stalled, terminal replies remain ordered. Keep
                // the outstanding close records within the live ID budget.
                let live_limit = service
                    .settings
                    .limits
                    .max_notifications
                    .min(usize::MAX as u64) as usize;
                if replaces.is_none()
                    && !service.closed.is_empty()
                    && service.engine.items().count() + service.closed.len() >= live_limit
                {
                    service.capacity();
                    service.error(invocation, WireError::LimitsExceeded);
                    return;
                }
                let cached = service.owners.get(sender).copied();
                let owner = cached.unwrap_or(service.next_owner);
                let output = service
                    .desktop
                    .route(&service.settings.layout.output, n.hints.coordinates());
                let decoration = Decoration {
                    progress: n.hints.progress(),
                    action_icons: n.hints.action_icons.unwrap_or(false),
                    previous_slot: None,
                };
                let previous = replaces
                    .and_then(|id| service.engine.item(id))
                    .map(|item| item.notice().urgency);
                let urgency = notice_urgency(&n);
                let plan = media::Plan::new(&mut n, &service.settings, previous, urgency);
                let notice = notice(*n, output, urgency, &plan);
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
                if let Some(revision) = result.iter().find_map(|effect| match effect {
                    core::Effect::Reply(_, Ok(core::Reply::Accepted(revision))) => Some(*revision),
                    _ => None,
                }) {
                    if cached.is_none() {
                        service.owners.insert(sender.into(), owner);
                        service.next_owner = owner.checked_add(1).expect("sender serial exhausted");
                    }
                    let raw_retained = service
                        .engine
                        .item(revision.id)
                        .unwrap()
                        .notice()
                        .raw_image_bytes
                        != 0;
                    service.media.accept(revision, plan, raw_retained);
                    service.decorations.insert(revision, decoration);
                    service.invalidate_frame();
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
        if owner.is_some() {
            service.pending_dirty = true;
            service.invalidate_frame();
        }
        drop(service);
        if let Some(owner) = owner {
            Self::transition(state, core::Event::Disconnect(owner), None);
        } else {
            Self::drive(state);
        }
    }

    fn invalidate_frame(&mut self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.dirty = true;
    }

    fn input(state: &Shared, input: Input) {
        match input {
            Input::Storage(result) => Self::storage_result(state, result),
            Input::RecoveryCleared {
                generation,
                cleared,
            } => {
                let mut s = state.borrow_mut();
                if s.storage_generation == generation {
                    if let Some((call, count)) = s.purge_waiting.take() {
                        s.storage.release(generation);
                        if cleared {
                            call.return_value(Some(
                                &grelot_protocol::control::Reply::Removed(count).encode(),
                            ));
                        } else {
                            s.error(call, WireError::StorageFailed);
                        }
                    }
                }
            }
            Input::Drawn {
                epoch,
                views,
                mounted,
                fit,
                completes,
                closed_menus,
                expandable,
            } => {
                let outputs = {
                    let mut s = state.borrow_mut();
                    s.mapped = mounted.into_iter().collect();
                    if completes {
                        s.flight = None;
                    }
                    if !fit.is_empty() && epoch == s.epoch.load(Ordering::Acquire) && s.fit != fit {
                        s.fit = fit;
                        Some(s.outputs())
                    } else {
                        None
                    }
                };
                if let Some(outputs) = outputs {
                    let effects = state
                        .borrow_mut()
                        .engine
                        .step(clock(), core::Event::Outputs(outputs));
                    Self::consume(state, effects, None);
                }
                for view in closed_menus {
                    let effects = state.borrow_mut().engine.step(
                        clock(),
                        core::Event::Pause {
                            view,
                            reason: core::Pause::Menu,
                            active: false,
                        },
                    );
                    Self::consume(state, effects, None);
                }
                for (view, expandable) in expandable {
                    let effects = state
                        .borrow_mut()
                        .engine
                        .step(clock(), core::Event::Expandable { view, expandable });
                    Self::consume(state, effects, None);
                }
                for view in views {
                    let effects = state
                        .borrow_mut()
                        .engine
                        .step(clock(), core::Event::Presented(view));
                    Self::consume(state, effects, None);
                }
                Self::drive(state);
            }
            Input::Desktop(desktop) => {
                let mut s = state.borrow_mut();
                if s.desktop.monitors != desktop.monitors {
                    s.fit.clear();
                    s.invalidate_frame();
                }
                if s.desktop.i3_socket != desktop.i3_socket {
                    s.i3_rules.clear();
                    if let Some(watcher) = &mut s.i3 {
                        watcher.set_path(desktop.i3_socket.clone());
                    }
                }
                s.desktop = desktop;
                drop(s);
                Self::update_outputs(state);
            }
            Input::I3 { epoch, rules } => {
                let mut s = state.borrow_mut();
                if s.i3
                    .as_ref()
                    .is_some_and(|watcher| watcher.epoch() == epoch)
                {
                    s.i3_rules = rules;
                    drop(s);
                    Self::update_outputs(state);
                }
            }
            Input::SuppressionFailed => state.borrow().stop.fail(Event::DisplayUnavailable),
            Input::Parsed {
                revision,
                generation,
                content,
            } => {
                let mut s = state.borrow_mut();
                if generation == s.content_generation {
                    s.parsing.remove(&revision);
                    if s.engine
                        .item(revision.id)
                        .is_some_and(|item| item.revision() == revision)
                    {
                        s.parsed.insert(revision, content);
                        s.dirty = true;
                    }
                }
                drop(s);
                Self::drive(state);
            }
            Input::Reloaded(validated) => Self::reload_finished(state, *validated),
            Input::SettingsApplied(generation) => {
                let mut s = state.borrow_mut();
                if s.ui_settings
                    .as_ref()
                    .is_some_and(|current| current.generation == generation)
                {
                    if let Some((call, result)) =
                        s.ui_settings.take().and_then(|current| current.reply)
                    {
                        call.return_value(Some(&wire_control::Reply::Reload(result).encode()));
                    }
                }
                drop(s);
                Self::drive(state);
            }
            Input::MediaDecoded(view, slot, serial, result) => {
                let mut s = state.borrow_mut();
                let Service { media, engine, .. } = &mut *s;
                if media.done(engine, view, slot, serial, result, clock()) {
                    s.dirty = true;
                }
                drop(s);
                Self::drive(state);
            }
            Input::AudioStopped(generation) => {
                Self::transition(state, core::Event::AudioSuppressed(generation), None)
            }
            Input::Interaction(event) => {
                if matches!(event, core::Event::OpenPending { .. }) {
                    let mut s = state.borrow_mut();
                    s.present_pending = true;
                    s.pending_dirty = true;
                }
                Self::transition(state, event, None);
            }
            Input::Selected {
                view,
                generation,
                event,
            } => {
                let current = state.borrow().engine.selection() == Some((view, generation));
                if current {
                    Self::input(state, *event);
                }
            }

            Input::FocusResult { generation, active } => {
                let mut s = state.borrow_mut();
                let selected =
                    s.engine.selection().map(|(_, generation)| generation) == Some(generation);
                if s.focus_call
                    .as_ref()
                    .is_some_and(|(current, _)| *current == generation)
                {
                    let (_, call) = s.focus_call.take().unwrap();
                    if active && selected {
                        call.return_value(None);
                    } else {
                        s.error(call, WireError::ActionUnavailable);
                    }
                }
                drop(s);
                if !active && selected {
                    Self::transition(state, core::Event::ExitInteraction, None);
                }
            }
            Input::PendingDrawn { generation, opened } => {
                let mut s = state.borrow_mut();
                let sent = s.pending_flight.take().unwrap_or_default();
                s.pending_visible = generation.filter(|_| opened);
                s.pending_mapped = if opened { sent } else { BTreeSet::new() };
                let should_open = s.engine.pending_generation();
                if let Some(call) = s.pending_call.take() {
                    if opened && generation.is_some() && generation == should_open {
                        call.return_value(None);
                    } else if generation == should_open {
                        s.error(call, WireError::ActionUnavailable);
                    } else {
                        s.pending_call = Some(call);
                    }
                }
                drop(s);
                if generation.is_some() && generation == should_open && !opened {
                    Self::transition(state, core::Event::ClosePending, None);
                } else {
                    Self::drive(state);
                }
            }
            Input::Dismiss(view) => Self::transition(state, core::Event::DismissView(view), None),
            Input::Pause {
                view,
                reason,
                active,
            } => Self::transition(
                state,
                core::Event::Pause {
                    view,
                    reason,
                    active,
                },
                None,
            ),
            Input::Action { view, key, token } => Self::transition(
                state,
                core::Event::Action {
                    source: core::ActionSource::Toast(view),
                    key,
                    token,
                },
                None,
            ),
            Input::OpenLink {
                view,
                index,
                content,
            } => Self::open_link(state, view, index, &content),
        }
    }

    fn outputs(&self) -> core::Outputs {
        let mut outputs = self
            .desktop
            .outputs(&self.fit, self.settings.behavior.max_visible as usize);
        for id in &self.fullscreen {
            if let Some(output) = outputs.active.get_mut(id) {
                output.fullscreen = true;
            }
        }
        outputs
    }

    fn update_outputs(state: &Shared) {
        let mut s = state.borrow_mut();
        let mut fullscreen = s.desktop.fullscreen.clone();
        fullscreen.extend(i3::affected(&s.desktop, &s.i3_rules));
        if s.fullscreen != fullscreen {
            s.fullscreen = fullscreen.clone();
            s.invalidate_frame();
            s.post(Command::Fullscreen(fullscreen));
        }
        let outputs = s.outputs();
        drop(s);
        Self::transition(state, core::Event::Outputs(outputs), None);
    }

    fn purge(&mut self, call: DBusMethodInvocation) {
        if self.purge.is_some() || self.purge_waiting.is_some() {
            self.error(call, WireError::StorageFailed);
            return;
        }
        let Some(cleared) = self.completions.reserve(true) else {
            self.error(call, WireError::StorageFailed);
            return;
        };
        self.storage_generation = self.storage.purge();
        self.purge = Some(Purge { call, cleared });
    }

    fn storage_result(state: &Shared, result: storage::ResultEvent) {
        match result {
            storage::ResultEvent::Saved {
                life,
                serial,
                saved,
            } => {
                let mut s = state.borrow_mut();
                if s.saves
                    .get(&life)
                    .is_some_and(|(active, _)| *active == serial)
                {
                    let (_, job) = s.saves.remove(&life).unwrap();
                    let effects = s
                        .engine
                        .step(clock(), core::Event::StorageResult { job, saved });
                    drop(s);
                    Self::consume(state, effects, None);
                }
            }
            storage::ResultEvent::Page {
                generation,
                rows,
                complete,
            } => {
                let mut s = state.borrow_mut();
                if generation != s.storage_generation || !s.recovering {
                    return;
                }
                if s.engine.locked() {
                    s.recovery_hidden = true;
                }
                if let Some(last) = rows.last() {
                    s.recovery_after = last.row;
                    s.storage.page(last.row, generation);
                }
                s.recovering = !complete;
                let effects = s.engine.step(clock(), core::Event::InstallRecovered(rows));
                if complete && !s.recovery_hidden {
                    s.present_recovery();
                }
                drop(s);
                Self::consume(state, effects, None);
            }
            storage::ResultEvent::Removed(rows) => {
                let mut s = state.borrow_mut();
                let effects = s
                    .engine
                    .step(clock(), core::Event::RemoveRecovered(rows.clone()));
                if !effects.is_empty() {
                    s.post(Command::RemoveRecovery {
                        rows,
                        empty: s.engine.recovered().next().is_none(),
                    });
                }
                drop(s);
                Self::consume(state, effects, None);
            }
            storage::ResultEvent::Purged { generation, count } => {
                let mut s = state.borrow_mut();
                let Some(purge) = s.purge.take() else { return };
                if let Some(count) = count {
                    s.recovering = false;
                    let rows = s.engine.recovered().map(|record| record.row).collect();
                    let effects = s.engine.step(clock(), core::Event::RemoveRecovered(rows));
                    s.post(Command::ClearRecovery {
                        generation,
                        reply: purge.cleared,
                    });
                    s.purge_waiting = Some((purge.call, count));
                    drop(s);
                    Self::consume(state, effects, None);
                } else {
                    s.storage.release(generation);
                    if s.recovering {
                        s.storage.page(s.recovery_after, generation);
                    }
                    s.error(purge.call, WireError::StorageFailed);
                }
            }
        }
        Self::drive(state);
    }

    fn present_recovery(&self) {
        let total = self.engine.recovered().count();
        if total == 0 || self.engine.locked() {
            return;
        }
        let critical = self
            .engine
            .recovered()
            .filter(|row| row.urgency == core::Urgency::Critical);
        let mode = match self.recovery_mode {
            config::RecoveryMode::Silent => return,
            config::RecoveryMode::Summary => Recovery::Summary {
                total,
                critical: critical.count(),
            },
            config::RecoveryMode::ReplayCritical => {
                let limit = self.settings.behavior.max_visible as usize;
                Recovery::Replay(critical.take(limit).cloned().collect())
            }
        };
        self.post(Command::Recover(mode));
    }

    fn open_link(state: &Shared, view: core::View, index: usize, rendered: &Arc<content::Content>) {
        let uri = {
            let s = state.borrow();
            s.engine
                .item(id(view))
                .filter(|item| item.view() == Some(view) && item.confirmed() && !s.engine.locked())
                .and_then(|_| s.parsed.get(&view.revision))
                .filter(|model| Arc::ptr_eq(model, rendered))
                .and_then(|body| body.links.get(index))
                .and_then(|link| link.url.as_ref())
                .filter(|url| content::permitted(url, &s.settings.links.allowed_schemes))
                .map(ToString::to_string)
        };
        let Some(uri) = uri else {
            Self::transition(
                state,
                core::Event::Pause {
                    view,
                    reason: core::Pause::Menu,
                    active: false,
                },
                None,
            );
            return;
        };
        let cancel = gio::Cancellable::new();
        {
            let mut s = state.borrow_mut();
            if s.launches.contains_key(&id(view)) {
                return;
            }
            if s.launches.len() >= 32 {
                drop(s);
                Self::transition(
                    state,
                    core::Event::Pause {
                        view,
                        reason: core::Pause::Menu,
                        active: false,
                    },
                    None,
                );
                return;
            }
            s.launches.insert(id(view), (view, cancel.clone()));
        }
        Self::transition(
            state,
            core::Event::Pause {
                view,
                reason: core::Pause::Menu,
                active: true,
            },
            None,
        );
        let weak = Rc::downgrade(state);
        gio::AppInfo::launch_default_for_uri_async(
            &uri,
            None::<&gio::AppLaunchContext>,
            Some(&cancel),
            move |result| {
                if let Some(state) = weak.upgrade() {
                    Self::link_finished(&state, view, result.is_ok());
                }
            },
        );
    }

    fn link_finished(state: &Shared, view: core::View, succeeded: bool) {
        let close =
            {
                let mut s = state.borrow_mut();
                if s.launches
                    .get(&id(view))
                    .is_none_or(|(current, _)| *current != view)
                {
                    return;
                }
                s.launches.remove(&id(view));
                if s.stop.requested() {
                    return;
                }
                let Some(item) = s.engine.item(id(view)).filter(|item| {
                    item.view() == Some(view) && item.confirmed() && !s.engine.locked()
                }) else {
                    return;
                };
                if !succeeded {
                    s.stop.log.report(Event::LinkLaunchFailed);
                }
                let usable = s.parsed.get(&view.revision).map_or(0, |model| {
                    model
                        .links
                        .iter()
                        .filter(|link| {
                            link.url.as_ref().is_some_and(|url| {
                                content::permitted(url, &s.settings.links.allowed_schemes)
                            })
                        })
                        .count()
                });
                succeeded
                    && content::close_after_open(
                        s.settings.links.on_open,
                        item.notice().resident,
                        item.owner().is_some() && !item.notice().actions.is_empty(),
                        usable,
                    )
            };
        if succeeded {
            let effects = {
                let mut s = state.borrow_mut();
                if s.engine.selected() == Some(view.revision.id) {
                    s.engine.step(clock(), core::Event::ExitInteraction)
                } else {
                    Vec::new()
                }
            };
            for effect in effects {
                if let core::Effect::Selection {
                    view, generation, ..
                } = effect
                {
                    state.borrow().post(Command::Selection {
                        view,
                        generation,
                        restore: false,
                        action: None,
                    });
                } else {
                    Self::consume(state, vec![effect], None);
                }
            }
        }
        let event = if close {
            core::Event::DismissView(view)
        } else {
            core::Event::Pause {
                view,
                reason: core::Pause::Menu,
                active: false,
            }
        };
        Self::transition(state, event, None);
    }

    fn signal(&self, recipient: core::Sender, signal: wire::Signal) {
        if let Some((destination, _)) = self.owners.iter().find(|(_, owner)| **owner == recipient) {
            let (member, body) = signal.encode();
            if self
                .connection
                .emit_signal(
                    Some(destination),
                    wire::PATH,
                    wire::NAME,
                    member,
                    Some(&body),
                )
                .is_err()
            {
                self.stop.fail(Event::BusUnavailable);
            }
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
        let restore = !effects.iter().any(|e| {
            matches!(
                e,
                core::Effect::ActionInvoked { .. }
                    | core::Effect::Pending { open: true, .. }
                    | core::Effect::HideAll(_)
            )
        });
        for effect in effects {
            match effect {
                core::Effect::Reply(request, reply) => {
                    let Some(invocation) = invocation
                        .take()
                        .or_else(|| state.borrow_mut().hold_calls.remove(&request))
                    else {
                        continue;
                    };
                    match reply {
                        Ok(core::Reply::Accepted(revision)) => invocation
                            .return_value(Some(&wire::Reply::Id(revision.id.get()).encode())),
                        Ok(core::Reply::Done) => invocation.return_value(None),
                        Ok(core::Reply::Hold(hold)) => {
                            invocation.return_value(Some(&(hold,).to_variant()))
                        }
                        Ok(core::Reply::HoldStatus(status)) => {
                            let status = match status {
                                core::HoldState::Pending => "pending",
                                core::HoldState::Active => "active",
                                core::HoldState::Absent => "absent",
                            };
                            invocation.return_value(Some(&(status,).to_variant()));
                        }
                        Ok(core::Reply::Dismissed(count)) => {
                            invocation.return_value(Some(&(count as u32,).to_variant()))
                        }
                        Err(error) => state.borrow().error(invocation, wire_error(error)),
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
                    state.borrow_mut().invalidate_frame();
                }
                core::Effect::InheritSlot { revision, previous } => {
                    if let Some(d) = state.borrow_mut().decorations.get_mut(&revision) {
                        d.previous_slot = Some(previous);
                    }
                }
                core::Effect::ActivationToken {
                    recipient,
                    id,
                    token,
                } => state
                    .borrow()
                    .signal(recipient, wire::Signal::ActivationToken(id.get(), token)),
                core::Effect::ActionInvoked { recipient, id, key } => state
                    .borrow()
                    .signal(recipient, wire::Signal::ActionInvoked(id.get(), key)),
                core::Effect::FirstDisplay(revision) => {
                    let mut s = state.borrow_mut();
                    let Service {
                        media,
                        engine,
                        completions,
                        ..
                    } = &mut *s;
                    media.first_display(engine, revision, clock(), completions);
                }
                core::Effect::HideAll(generation) => {
                    let mut s = state.borrow_mut();
                    s.recovery_hidden = true;
                    s.presentation_epoch.fetch_add(1, Ordering::AcqRel);
                    s.present_pending = false;
                    if let Some(call) = s.pending_call.take() {
                        s.error(call, WireError::Locked);
                    }
                    s.invalidate_frame();
                    if let Some(reply) = s.safety.reserve(true) {
                        s.post(Command::Suppress { generation, reply });
                    } else {
                        s.stop.fail(Event::ChannelFailure);
                    }
                }
                core::Effect::SuppressionEnded(_) => {
                    state
                        .borrow()
                        .presentation_epoch
                        .fetch_add(1, Ordering::AcqRel);
                }
                core::Effect::StopAudio(generation) => {
                    let mut s = state.borrow_mut();
                    let Service {
                        media,
                        safety,
                        stop,
                        ..
                    } = &mut *s;
                    if !media.stop_all(safety, generation) {
                        stop.fail(Event::ChannelFailure);
                    }
                }
                core::Effect::Deadline(next) => state.borrow_mut().lifecycle_deadline = next,
                core::Effect::Selection {
                    view,
                    generation,
                    action,
                } => {
                    let mut s = state.borrow_mut();
                    if s.focus_call
                        .as_ref()
                        .is_some_and(|(current, _)| *current != generation)
                    {
                        let (_, call) = s.focus_call.take().unwrap();
                        s.error(call, WireError::ActionUnavailable);
                    }
                    s.post(Command::Selection {
                        view,
                        generation,
                        restore,
                        action,
                    });
                }
                core::Effect::ActionPicker(view) => state.borrow().post(Command::Picker(view)),
                core::Effect::Expand { view, expanded } => {
                    state.borrow().post(Command::Expand(view, expanded))
                }
                core::Effect::Pending { .. } | core::Effect::PendingChanged => {
                    state.borrow_mut().pending_dirty = true;
                }
                core::Effect::CapacityWarning => state.borrow_mut().capacity(),
                core::Effect::Save {
                    job,
                    original_timestamp,
                    lifetime,
                } => {
                    let mut s = state.borrow_mut();
                    let accepted = s
                        .engine
                        .item(job.revision.id)
                        .filter(|item| item.revision() == job.revision)
                        .and_then(|item| {
                            s.storage.save(lifetime, item.notice(), original_timestamp)
                        });
                    if let Some(serial) = accepted {
                        s.saves.insert(lifetime, (serial, job));
                    } else {
                        s.saves.remove(&lifetime);
                    }
                }
                core::Effect::InvalidateSaved(lifetime) => {
                    let mut s = state.borrow_mut();
                    s.saves.remove(&lifetime);
                    s.storage.erase(lifetime);
                }
                core::Effect::DeleteRecovered(row) => {
                    state.borrow().storage.delete(row);
                }
                core::Effect::DeleteRecoveredThrough(row) => {
                    state.borrow().storage.delete_through(row)
                }
                _ => {}
            }
        }
    }

    fn post(&self, command: Command) {
        if let Command::Selection { generation, .. } = &command {
            self.selection_epoch.store(*generation, Ordering::Release);
        }
        if !self.ui.reserve(true).is_some_and(|permit| {
            permit.send((self.presentation_epoch.load(Ordering::Acquire), command))
        }) {
            self.stop.fail(Event::ChannelFailure);
        }
    }

    fn capacity(&mut self) {
        self.stop.log.report(Event::CapacityWarning);
        let at = clock();
        if self
            .capacity_at
            .is_none_or(|last| at.saturating_sub(last) >= 1000)
            && !self.engine.locked()
        {
            self.capacity_at = Some(at);
            self.post(Command::Capacity);
        }
    }

    fn pending_snapshot(&mut self) {
        if !self.pending_dirty || self.pending_flight.is_some() {
            return;
        }
        self.pending_dirty = false;
        let generation = self.engine.pending_generation();
        if generation.is_none() && self.pending_visible.is_none() {
            return;
        }
        let rows: Vec<PendingRow> = if generation.is_some() {
            let mut rows: Vec<_> = self.engine.pending().collect();
            rows.sort_by_key(|item| std::cmp::Reverse(item.arrival()));
            rows.into_iter()
                .map(|item| PendingRow {
                    target: PendingTarget::Live(item.revision()),
                    app: item.notice().app_name.clone(),
                    summary: item.notice().summary.clone(),
                    body: item.notice().body.clone(),
                    category: item.notice().category.clone(),
                    connected: item.owner().is_some(),
                    actions: item.notice().actions.clone(),
                    original_timestamp: None,
                })
                .chain(self.engine.recovered().rev().map(PendingRow::recovered))
                .collect()
        } else {
            if let Some(call) = self.pending_call.take() {
                self.error(call, WireError::ActionUnavailable);
            }
            Vec::new()
        };
        self.pending_flight = Some(
            rows.iter()
                .filter_map(|row| row.target.live().map(|revision| revision.id))
                .collect(),
        );
        let present = std::mem::take(&mut self.present_pending);
        self.post(Command::Pending {
            generation,
            rows,
            present,
        });
    }

    fn drive(state: &Shared) {
        let mut s = state.borrow_mut();
        if s.stop.requested() || !s.ready {
            return;
        }
        let callback = s.watch_changed.clone();
        let reload_available = s.ui_settings.is_none();
        if !s.reload.tick(clock(), &callback, reload_available) {
            s.stop.fail(Event::ChannelFailure);
            return;
        }
        s.arm(state);
        control::publish(&mut s);
        s.pending_snapshot();
        while let Some(closed) = s.closed.front() {
            if s.pending_mapped.contains(&closed.id)
                || s.pending_flight
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&closed.id))
                || s.mapped.contains(&closed.id)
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
        let current_views: BTreeSet<_> = s
            .engine
            .items()
            .filter_map(core::Item::view)
            .map(|view| view.generation)
            .collect();
        s.launches.retain(|_, (view, cancel)| {
            if current_views.contains(&view.generation) {
                true
            } else {
                cancel.cancel();
                false
            }
        });
        let live_owners: BTreeSet<_> = s.engine.items().filter_map(core::Item::owner).collect();
        s.owners.retain(|_, owner| live_owners.contains(owner));

        {
            let Service {
                media,
                engine,
                parsed,
                settings,
                completions,
                ..
            } = &mut *s;
            media.reconcile(engine);
            media.show_images(engine, parsed, settings, completions);
        }
        if !s.dirty || s.flight.is_some() || s.ui_settings.is_some() {
            return;
        }
        let Some(reply) = s.completions.reserve(true) else {
            return;
        };
        let Some(frame) = s.frames.reserve(false) else {
            return;
        };
        let live: BTreeSet<_> = s.engine.items().map(core::Item::revision).collect();
        s.decorations.retain(|revision, _| live.contains(revision));
        s.parsed.retain(|revision, _| live.contains(revision));
        let max = s.settings.behavior.max_visible as usize;
        let mut candidates = Vec::new();
        for monitor in &s.desktop.monitors {
            let assigned = s.engine.stack(monitor.id);
            candidates.extend(assigned.iter().map(|view| view.revision));
            let mut queue: Vec<_> = s
                .engine
                .items()
                .filter(|item| {
                    item.notice().output == monitor.id
                        && item.view().is_none()
                        && item.state() == core::State::Waiting
                        && !s.engine.media_suppressed(item.revision().id)
                })
                .collect();
            queue.sort_by_key(|item| {
                (
                    item.notice().urgency != core::Urgency::Critical,
                    item.arrival(),
                )
            });
            candidates.extend(queue.into_iter().take(max).map(core::Item::revision));
        }
        let mut awaiting = false;
        for revision in &candidates {
            if s.parsed.contains_key(revision) {
                continue;
            }
            awaiting = true;
            if s.parsing.contains(revision) {
                continue;
            }
            let Some(reply) = s.completions.reserve(true) else {
                break;
            };
            let full = &s.engine.item(revision.id).unwrap().notice().body;
            let text = content::prefix(full, content::MAX_BODY).to_owned();
            let truncated = text.len() != full.len();
            if s.parse_work
                .try_send(ParseJob {
                    revision: *revision,
                    text,
                    truncated,
                    detect: s.settings.links.auto_detect,
                    generation: s.content_generation,
                    reply,
                })
                .is_err()
            {
                break;
            }
            s.parsing.insert(*revision);
        }
        if awaiting {
            return;
        }
        let toasts: Vec<_> = candidates
            .into_iter()
            .map(|revision| {
                let item = s.engine.item(revision.id).unwrap();
                let n = item.notice();
                let media = s.decorations.get(&revision).cloned().unwrap_or_default();
                Toast {
                    view: item.view(),
                    revision,
                    lifetime: item.arrival(),
                    output: n.output,
                    app: display_text(&n.app_name),
                    summary: display_text(&n.summary),
                    content: s.parsed[&revision].clone(),
                    urgency: n.urgency,
                    connected: item.owner().is_some(),
                    actions: n.actions.clone(),
                    progress: media.progress,
                    media,
                    frames: s.media.frames(revision),
                }
            })
            .collect();
        s.flight = Some(toasts.iter().filter_map(|t| t.view.map(id)).collect());
        s.dirty = false;
        if !frame.send(Draw {
            toasts,
            epoch: s.epoch.load(Ordering::Acquire),
            reply,
        }) {
            s.stop.fail(Event::ChannelFailure);
        }
    }

    fn arm(&mut self, state: &Shared) {
        let next = [
            self.lifecycle_deadline.map(|d| d.due),
            self.reload.next_deadline(self.ui_settings.is_none()),
        ]
        .into_iter()
        .flatten()
        .min();
        if next == self.armed.as_ref().map(|(due, _)| *due) {
            return;
        }
        if let Some((_, source)) = self.armed.take() {
            source.destroy();
        }
        let Some(due) = next else { return };
        let weak = ThreadGuard::new(Rc::downgrade(state));
        let duration = Duration::from_millis(due.saturating_sub(clock()).min(u64::from(u32::MAX)));
        let source = glib::source::timeout_source_new(
            duration,
            Some("grelot-deadline"),
            Priority::DEFAULT,
            move || {
                if let Some(state) = weak.get_ref().upgrade() {
                    let mut s = state.borrow_mut();
                    s.armed.take();
                    let now = clock();
                    let wake = s.lifecycle_deadline.filter(|d| d.due <= now);
                    let stopping = s.stop.requested();
                    drop(s);
                    if !stopping {
                        if let Some(deadline) = wake {
                            Self::transition(&state, core::Event::Wake(deadline), None);
                        } else {
                            Self::drive(&state);
                        }
                    }
                }
                ControlFlow::Break
            },
        );
        source.attach(Some(&self.context));
        self.armed = Some((due, source));
    }

    fn reload_finished(state: &Shared, validated: reload::Validated) {
        let mut s = state.borrow_mut();
        let Some((call, candidate)) = s.reload.finish(validated, clock()) else {
            drop(s);
            Self::drive(state);
            return;
        };
        match candidate {
            Ok(candidate) => {
                let effects = s.apply_settings(candidate.settings, call);
                drop(s);
                Self::consume(state, effects, None);
            }
            Err(problem) => {
                s.stop.log.report(Event::ConfigRejected(problem));
                if let Some(call) = call {
                    s.error(call, WireError::InvalidConfig);
                }
                drop(s);
            }
        }
        Self::drive(state);
    }

    fn apply_settings(
        &mut self,
        mut requested: config::Settings,
        mut call: Option<DBusMethodInvocation>,
    ) -> Vec<core::Effect> {
        let previous = self.settings.clone();
        let active = previous.behavior.icon_mode;
        let wanted = requested.behavior.icon_mode;
        let pending = (wanted != active).then(|| wire_control::IconChange {
            active: wire_icon(active),
            requested: wire_icon(wanted),
        });
        if pending != self.restart_pending && pending.is_some() {
            self.stop.log.report(Event::RestartPending);
        }
        self.restart_pending = pending;
        requested.behavior.icon_mode = active;
        let applied = requested.changed_paths(&previous);
        let acknowledge = |call: Option<DBusMethodInvocation>, applied, pending| {
            if let Some(call) = call {
                let reply = wire_control::Reply::Reload(wire_control::Reload {
                    applied,
                    restart_pending: pending,
                });
                call.return_value(Some(&reply.encode()));
            }
        };

        if !self.valid_config
            || previous.pending.persistent != requested.pending.persistent
            || previous.pending.max_age_hours != requested.pending.max_age_hours
            || previous.pending.max_saved_items != requested.pending.max_saved_items
        {
            self.storage
                .configure(storage::Policy::from_settings(&requested, true), false);
            if !requested.pending.persistent {
                self.recovering = false;
                self.recovery_hidden = true;
            }
        }
        self.valid_config = true;
        if applied.is_empty() {
            acknowledge(call.take(), applied, pending);
            return Vec::new();
        }

        let settings = Arc::new(requested);
        let links = previous.links != settings.links;
        let icons = previous.layout.icon_size != settings.layout.icon_size;
        // Output preference belongs to the accepted revision. A route-only
        // change does not invalidate measurements or pressed controls.
        let layout_changed = applied
            .iter()
            .any(|path| path.starts_with("layout.") && path != "layout.output");
        let measure = layout_changed
            || previous.theme != settings.theme
            || previous.progress != settings.progress
            || previous.behavior.max_visible != settings.behavior.max_visible;
        let reflow = measure
            || previous.animation != settings.animation
            || previous.behavior.fullscreen != settings.behavior.fullscreen
            || previous.behavior.body_click_fallback != settings.behavior.body_click_fallback
            || previous.keyboard != settings.keyboard
            || links;
        let mut canceled_launches = Vec::new();
        if links {
            // A launch already dispatched may have taken effect. Cancel any
            // remaining work and ignore callbacks from the old policy.
            for (_, (view, cancel)) in std::mem::take(&mut self.launches) {
                cancel.cancel();
                canceled_launches.push(view);
            }
        }
        if previous.links.auto_detect != settings.links.auto_detect {
            self.content_generation += 1;
            self.parsed.clear();
            self.parsing.clear();
        }
        self.media.configure(&previous, &settings);
        self.settings = settings.clone();
        self.reload
            .settings(&settings.config, clock(), &self.watch_changed.clone());

        if measure {
            self.fit.clear();
        }
        let outputs = self.outputs();
        let mut effects = self.engine.step(
            clock(),
            core::Event::Reconfigure {
                settings: lifecycle_settings(&settings),
                outputs,
            },
        );
        for view in canceled_launches {
            effects.extend(self.engine.step(
                clock(),
                core::Event::Pause {
                    view,
                    reason: core::Pause::Menu,
                    active: false,
                },
            ));
        }
        if reflow || icons {
            self.invalidate_frame();
            self.config_generation += 1;
            let generation = self.config_generation;
            let Some(reply) = self.safety.reserve(true) else {
                self.stop.fail(Event::ChannelFailure);
                return effects;
            };
            self.post(Command::Configure {
                settings,
                generation,
                reply,
            });
            self.ui_settings = Some(UiSettings {
                generation,
                reply: call.take().map(|call| {
                    (
                        call,
                        wire_control::Reload {
                            applied,
                            restart_pending: pending,
                        },
                    )
                }),
            });
        } else {
            acknowledge(call.take(), applied, pending);
        }
        effects
    }
}

fn wire_icon(icon: config::IconMode) -> wire::IconMode {
    match icon {
        config::IconMode::Multi => wire::IconMode::Multi,
        config::IconMode::Static => wire::IconMode::Static,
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

fn notice_urgency(n: &wire::Notification) -> core::Urgency {
    match n.hints.urgency() {
        wire::Urgency::Low => core::Urgency::Low,
        wire::Urgency::Normal => core::Urgency::Normal,
        wire::Urgency::Critical => core::Urgency::Critical,
    }
}

fn notice(
    n: wire::Notification,
    output: core::Output,
    urgency: core::Urgency,
    media: &media::Plan,
) -> core::Notice {
    let actions = n
        .action_pairs()
        .map(|(key, label)| core::Action {
            key: key.into(),
            label: label.into(),
        })
        .collect();
    let tag = n.hints.stack_tag().map(str::to_owned);
    core::Notice {
        app_name: n.app_name,
        summary: n.summary,
        body: n.body,
        category: n.hints.category,
        tag,
        actions,
        urgency,
        resident: n.hints.resident.unwrap_or(false),
        transient: n.hints.transient.unwrap_or(false),
        timeout: n.expire_timeout,
        output,
        image: None,
        adapter_bytes: media.metadata_bytes(),
        raw_image_bytes: media.raw_bytes(),
    }
}

fn lifecycle_settings(s: &config::Settings) -> core::Settings {
    core::Settings {
        default_timeout: s.behavior.default_timeout_ms as u32,
        critical_respect_timeout: s.behavior.critical_respect_timeout,
        stack_tags: s.compatibility.stack_tags,
        persistent: s.pending.persistent,
        fullscreen: match s.behavior.fullscreen {
            config::Fullscreen::Show => core::Fullscreen::Show,
            config::Fullscreen::CriticalOnly => core::Fullscreen::CriticalOnly,
            config::Fullscreen::Suppress => core::Fullscreen::Suppress,
        },
        hover: match s.behavior.pause_on_hover {
            config::Hover::Always => core::Hover::Always,
            config::Hover::DefaultOnly => core::Hover::DefaultOnly,
            config::Hover::Never => core::Hover::Never,
        },
        max_visible: s.behavior.max_visible as usize,
        stack: match s.layout.stack_order {
            config::Order::Oldest => core::Stack::OldestFirst,
            config::Order::Newest => core::Stack::NewestFirst,
            config::Order::Urgency => core::Stack::UrgencyFirst,
        },
        targeting: match s.keyboard.default_target {
            config::Target::NewestFocused => core::TargetPolicy::NewestFocused,
            config::Target::OldestFocused => core::TargetPolicy::OldestFocused,
            config::Target::NewestGlobal => core::TargetPolicy::NewestGlobal,
            config::Target::OldestGlobal => core::TargetPolicy::OldestGlobal,
            config::Target::HighestUrgency => core::TargetPolicy::HighestUrgency,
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
    }
}

fn wire_error(error: core::Error) -> WireError {
    match error {
        core::Error::UnknownClose => WireError::UnknownClose,
        core::Error::StaleReplacement => WireError::StaleReplacement,
        core::Error::AccessDenied => WireError::AccessDenied,
        core::Error::LimitsExceeded => WireError::LimitsExceeded,
        core::Error::Locked => WireError::Locked,
        core::Error::NoTarget => WireError::NoTarget,
        core::Error::UnknownOutput => WireError::UnknownOutput,
        core::Error::ActionUnavailable | core::Error::Cancelled => WireError::ActionUnavailable,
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
        if target == 3 {
            simulate_lock(ctx, state);
            return;
        }
        if target == 4 {
            simulate_recovery_lock(ctx, state);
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
                        confirmed |= s.lifecycle_deadline.is_some() && s.mapped.contains(&id);
                        if confirmed
                            && s.lifecycle_deadline.is_none()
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
                    if !confirmed || s.lifecycle_deadline.is_some() || !s.mapped.is_empty() {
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
                        let previous = state.borrow().engine.item(id)?.view()?;
                        {
                            let mut service = state.borrow_mut();
                            // Simulate a delayed successful handler response for
                            // the current view across an independent replace.
                            service
                                .launches
                                .insert(id, (previous, gio::Cancellable::new()));
                        }
                        let (method, params) =
                            wire::Request::Notify(Box::new(wire::Notification {
                                replaces_id: id.get(),
                                summary: "Current revision".into(),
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
                        let before = state.borrow().engine.item(id)?.revision();
                        Service::link_finished(&state, previous, true);
                        if state.borrow().engine.item(id)?.revision() != before
                            || before == previous.revision
                        {
                            return None;
                        }
                        println!(
                            "STALE_LINK successful_obsolete_completion_preserved_current_id=true"
                        );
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

    fn simulate_recovery_lock(ctx: &MainContext, state: &Shared) {
        Service::transition(state, core::Event::AutomaticLock(true), None);
        let weak = Rc::downgrade(state);
        ctx.spawn_local(async move {
            let Some(state) = weak.upgrade() else { return };
            let app = state.borrow().stop.clone();
            for _ in 0..100 {
                if !state.borrow().recovering {
                    break;
                }
                glib::timeout_future(Duration::from_millis(10)).await;
            }
            let hidden = || {
                std::process::Command::new("xwininfo")
                    .args(["-root", "-tree"])
                    .output()
                    .ok()
                    .is_some_and(|tree| {
                        tree.status.success()
                            && !String::from_utf8_lossy(&tree.stdout).contains("Grelot recover")
                    })
            };
            let restored = {
                let s = state.borrow();
                !s.recovering && s.engine.locked() && s.engine.recovered().count() == 2
            };
            if !restored || !hidden() {
                app.fail(Event::ChannelFailure);
                return;
            }
            Service::transition(&state, core::Event::AutomaticLock(false), None);
            glib::timeout_future(Duration::from_millis(140)).await;
            if state.borrow().engine.locked() || !hidden() {
                app.fail(Event::ChannelFailure);
                return;
            }
            VERIFIED.store(4, Ordering::Release);
            println!("M08 two saved records loaded; recovery views stayed hidden through unlock");
            app.request();
        });
    }

    #[test]
    #[ignore = "runs inside the isolated session bus and X11 fixture with a seeded store"]
    fn saved_recovery_stays_hidden_during_startup_lock() {
        INJECT.store(4, Ordering::Release);
        VERIFIED.store(0, Ordering::Release);
        let startup = config::startup(config::current_config().as_deref());
        assert!(startup.allows_retention_cleanup());
        let writer = crate::diagnostics::Writer::start(io::sink(), false);
        assert!(crate::runtime::run(
            startup.candidate.settings,
            writer.sink.clone()
        ));
        assert!(writer.shutdown());
        assert_eq!(VERIFIED.load(Ordering::Acquire), 4);
    }

    fn simulate_lock(ctx: &MainContext, state: &Shared) {
        let weak = Rc::downgrade(state);
        let (bus, stop) = {
            let service = state.borrow();
            (service.connection.clone(), service.stop.clone())
        };
        ctx.spawn_local(async move {
            let Some(service)=weak.upgrade() else {
                stop.fail(Event::ChannelFailure);
                return;
            };
            if exercise_lock(&service, &bus).await.is_some(){
                VERIFIED.store(3, Ordering::Release);
                println!("M07 simulated lock cancelled focus entry and closed Pending; only toast returned");
                stop.request();
            }else{
                stop.fail(Event::ChannelFailure);
            }
        });
    }

    async fn exercise_lock(service: &Shared, bus: &DBusConnection) -> Option<()> {
        let (method, params) = wire::Request::Notify(Box::new(wire::Notification {
            summary: "Suppression fixture".into(),
            expire_timeout: 0,
            ..Default::default()
        }))
        .encode();
        let (number,) = bus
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
            .ok()?
            .get::<(u32,)>()?;
        let id = core::Id::new(number)?;

        Service::transition(service, core::Event::OpenPending { request: 0 }, None);
        for _ in 0..100 {
            if service.borrow().pending_visible.is_some()
                && service.borrow().engine.item(id)?.confirmed()
            {
                break;
            }
            glib::timeout_future(Duration::from_millis(15)).await;
        }
        service.borrow().pending_visible?;
        Service::transition(
            service,
            core::Event::Focus {
                request: 0,
                target: core::Target {
                    id: Some(id),
                    output: None,
                },
            },
            None,
        );
        service.borrow().engine.selection()?;
        Service::transition(service, core::Event::AutomaticLock(true), None);
        for _ in 0..100 {
            if service.borrow().pending_visible.is_none() && service.borrow().mapped.is_empty() {
                break;
            }
            glib::timeout_future(Duration::from_millis(15)).await;
        }
        {
            let s = service.borrow();
            if !s.engine.locked()
                || s.engine.selection().is_some()
                || s.engine.pending_open()
                || s.pending_visible.is_some()
                || !s.mapped.is_empty()
            {
                return None;
            }
        }
        Service::transition(service, core::Event::AutomaticLock(false), None);
        for _ in 0..100 {
            if service.borrow().engine.item(id)?.confirmed() {
                break;
            }
            glib::timeout_future(Duration::from_millis(15)).await;
        }
        let s = service.borrow();
        if s.engine.locked()
            || s.engine.selection().is_some()
            || s.engine.pending_open()
            || s.pending_visible.is_some()
            || !s.engine.item(id)?.confirmed()
        {
            return None;
        }
        Some(())
    }

    #[test]
    #[ignore = "runs inside the isolated session bus and X11 fixture"]
    fn simulated_lock_closes_pending_and_cancels_keyboard_entry() {
        INJECT.store(3, Ordering::Release);
        VERIFIED.store(0, Ordering::Release);
        let writer = crate::diagnostics::Writer::start(io::sink(), false);
        assert!(crate::runtime::run(
            config::builtins().settings,
            writer.sink.clone()
        ));
        assert!(writer.shutdown());
        assert_eq!(VERIFIED.load(Ordering::Acquire), 3);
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
            let endpoint = Endpoint::configured().unwrap();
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
