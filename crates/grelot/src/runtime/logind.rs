//! Observe the graphical session; lock requests may suppress early, while
//! release of a confirmed automatic lock requires a verified LockedHint.
//! Manager sleep events pause visible-time budgets independently of locking.
use gio::{DBusCallFlags, DBusConnection, DBusSignalFlags};
use glib::{
    MainContext, Variant, VariantTy,
    variant::{ObjectPath, ToVariant},
};
use grelot_core::Event;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    future::poll_fn,
    rc::Rc,
    task::{Poll, Waker},
    time::{Duration, Instant},
};

const BUS: &str = "org.freedesktop.DBus";
const LOGIN: &str = "org.freedesktop.login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const CALL_MS: i32 = 325;
const INITIAL: Duration = Duration::from_millis(650);
type Properties = BTreeMap<String, Variant>;
type Key = (String, ObjectPath);

#[derive(Default)]
struct Observed {
    epoch: u64,
    wake: Option<Waker>,
    binding: Option<Key>,
    requests: BTreeMap<Key, bool>,
    locked: bool,
    sleeping: bool,
    sleep_epoch: u64,
}
impl Observed {
    fn changed(&mut self) {
        self.epoch += 1;
        if let Some(waker) = self.wake.take() {
            waker.wake();
        }
    }

    fn set(&mut self, locked: bool) -> Option<bool> {
        (std::mem::replace(&mut self.locked, locked) != locked).then_some(locked)
    }

    fn sleep(&mut self, sleeping: bool) -> Option<Event> {
        self.sleep_epoch = self.sleep_epoch.wrapping_add(1);
        (std::mem::replace(&mut self.sleeping, sleeping) != sleeping)
            .then_some(Event::Suspend(sleeping))
    }

    fn request(&mut self, key: Key, locked: bool) -> Option<bool> {
        self.changed();
        if self.requests.len() < 32 || self.requests.contains_key(&key) {
            self.requests.insert(key.clone(), locked);
        }
        if locked && self.binding.as_ref() == Some(&key) {
            self.set(true)
        } else {
            None
        }
    }

    fn confirmed(&mut self, key: Key, value: bool) -> Option<bool> {
        let early = self.requests.get(&key) == Some(&true);
        self.requests.retain(|candidate, _| *candidate == key);
        if value || !early {
            self.requests.remove(&key);
        }
        self.binding = Some(key);
        self.set(value || early)
    }
}

pub(super) struct Watch(glib::JoinHandle<()>);
impl Drop for Watch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) fn watch(context: &MainContext, update: impl Fn(Event) + 'static) -> Option<Watch> {
    let display = display_number(&std::env::var("DISPLAY").ok()?)?;
    let update = Rc::new(update);
    let initial = Rc::new(Cell::new(false));
    let observed = Rc::new(RefCell::new(Observed::default()));
    let handler = context.spawn_local({
        let initial = initial.clone();
        async move {
            let uid = uid();
            let mut retry = Duration::from_millis(200);
            loop {
                if let Ok(bus) = gio::bus_get_future(gio::BusType::System).await {
                    if !bus.is_closed() {
                        observe(&bus, &observed, &update, &initial, uid, display).await;
                    }
                }
                initial.set(true);
                glib::timeout_future(retry).await;
                retry = (retry * 2).min(Duration::from_secs(3));
            }
        }
    });
    context.block_on(async {
        let deadline = Instant::now() + INITIAL;
        while !initial.get() && Instant::now() < deadline {
            glib::timeout_future(Duration::from_millis(10)).await;
        }
    });
    Some(Watch(handler))
}

#[allow(unsafe_code)]
fn uid() -> u32 {
    // SAFETY: getuid has no arguments or preconditions.
    unsafe { libc::getuid() }
}

fn display_number(value: &str) -> Option<u32> {
    let local = value
        .strip_prefix("unix/")
        .or_else(|| value.strip_prefix("unix"))
        .unwrap_or(value)
        .strip_prefix(':')?;
    let (number, screen) = local.split_once('.').unwrap_or((local, "0"));
    screen.parse::<u32>().ok()?;
    number.parse().ok()
}

async fn wait(observed: &RefCell<Observed>, epoch: u64, interval: Duration) {
    let mut time = glib::timeout_future(interval);
    poll_fn(|cx| {
        let mut state = observed.borrow_mut();
        if state.epoch != epoch {
            return Poll::Ready(());
        }
        state.wake = Some(cx.waker().clone());
        time.as_mut().poll(cx)
    })
    .await;
    observed.borrow_mut().wake = None;
}

async fn observe(
    bus: &DBusConnection,
    observed: &Rc<RefCell<Observed>>,
    update: &Rc<impl Fn(Event) + 'static>,
    initial: &Cell<bool>,
    uid: u32,
    display: u32,
) {
    let owners = bus.subscribe_to_signal(
        Some(BUS),
        Some(BUS),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        Some(LOGIN),
        DBusSignalFlags::NONE,
        {
            let observed = observed.clone();
            let update = update.clone();
            move |_| {
                let mut state = observed.borrow_mut();
                state.binding = None;
                state.requests.clear();
                state.changed();
                let event = state.sleep(false);
                drop(state);
                if let Some(event) = event {
                    update(event);
                }
            }
        },
    );
    let managers = bus.subscribe_to_signal(
        Some(LOGIN),
        Some(MANAGER),
        None,
        Some(MANAGER_PATH),
        None,
        DBusSignalFlags::NONE,
        {
            let observed = observed.clone();
            let update = update.clone();
            move |signal| {
                let mut state = observed.borrow_mut();
                match signal.signal_name {
                    "PrepareForSleep" => {
                        let event = signal
                            .parameters
                            .get::<(bool,)>()
                            .and_then(|(sleeping,)| state.sleep(sleeping));
                        drop(state);
                        if let Some(event) = event {
                            update(event);
                        }
                    }
                    "SessionNew" => state.changed(),
                    "SessionRemoved" => {
                        if let Some((_, path)) = signal.parameters.get::<(String, ObjectPath)>() {
                            if state
                                .binding
                                .as_ref()
                                .is_some_and(|(_, current)| *current == path)
                            {
                                state.binding = None;
                            }
                        }
                        state.changed();
                    }
                    _ => {}
                }
            }
        },
    );
    let requests = bus.subscribe_to_signal(
        None,
        Some(SESSION),
        None,
        None,
        None,
        DBusSignalFlags::NONE,
        {
            let observed = observed.clone();
            let update = update.clone();
            move |signal| {
                let locked = match signal.signal_name {
                    "Lock" => true,
                    "Unlock" => false,
                    _ => return,
                };
                if !gio::dbus_is_unique_name(signal.sender_name) || !signal.parameters.is::<()>() {
                    return;
                }
                let Ok(path) = ObjectPath::try_from(signal.object_path) else {
                    return;
                };
                let result = observed
                    .borrow_mut()
                    .request((signal.sender_name.to_owned(), path), locked);
                if let Some(locked) = result {
                    update(Event::AutomaticLock(locked));
                }
            }
        },
    );
    let properties = bus.subscribe_to_signal(
        None,
        Some(PROPERTIES),
        Some("PropertiesChanged"),
        None,
        Some(SESSION),
        DBusSignalFlags::NONE,
        {
            let observed = observed.clone();
            let update = update.clone();
            move |signal| {
                let mut state = observed.borrow_mut();
                if let Some((_, current)) = &state.binding {
                    if !state.binding.as_ref().is_some_and(|(owner, _)| {
                        owner == signal.sender_name && current.as_str() == signal.object_path
                    }) {
                        return;
                    }
                }
                // Refetch the full session identity and hint, so a change of
                // session properties cannot accidentally clear suppression.
                state.changed();
                let result = state.binding.clone().and_then(|key| {
                    let (_, changes, invalidated) =
                        signal
                            .parameters
                            .get::<(String, Properties, Vec<String>)>()?;
                    if changes.len() != 1
                        || !invalidated.is_empty()
                        || value::<bool>(&changes, "LockedHint") != Some(true)
                    {
                        return None;
                    }
                    state.confirmed(key, true)
                });
                drop(state);
                if let Some(locked) = result {
                    update(Event::AutomaticLock(locked));
                }
            }
        },
    );
    // Sleep discovery must not delay verification of the initial session lock.
    let sleep_probe = MainContext::ref_thread_default().spawn_local({
        let bus = bus.clone();
        let observed = observed.clone();
        let update = update.clone();
        let sleep_epoch = observed.borrow().sleep_epoch;
        async move {
            let preparing = call(
                &bus,
                LOGIN,
                MANAGER_PATH,
                PROPERTIES,
                "Get",
                &(MANAGER, "PreparingForSleep").to_variant(),
                VariantTy::new("(v)").unwrap(),
            )
            .await
            .and_then(|reply| reply.get::<(Variant,)>())
            .and_then(|(value,)| value.get::<bool>());
            let event = {
                let mut state = observed.borrow_mut();
                if state.sleep_epoch == sleep_epoch {
                    preparing.and_then(|sleeping| state.sleep(sleeping))
                } else {
                    None
                }
            };
            if let Some(event) = event {
                update(event);
            }
        }
    });
    let mut retry = Duration::from_millis(180);
    while !bus.is_closed() {
        let epoch = observed.borrow().epoch;
        let found = discover(bus, uid, display).await;
        let (stale, verified, result) = {
            let mut state = observed.borrow_mut();
            let stale = state.epoch != epoch;
            let verified = found.is_some() && !stale;
            let result = if stale {
                None
            } else if let Some((key, locked)) = found {
                state.confirmed(key, locked)
            } else {
                state.binding = None;
                None
            };
            (stale, verified, result)
        };
        if let Some(locked) = result {
            update(Event::AutomaticLock(locked));
        }
        if !stale {
            initial.set(true);
        }
        if verified {
            retry = Duration::from_millis(180);
        } else {
            retry = (retry * 2).min(Duration::from_secs(3));
        }
        if !stale {
            wait(
                observed,
                epoch,
                if verified {
                    Duration::from_secs(4)
                } else {
                    retry
                },
            )
            .await;
        }
    }
    sleep_probe.abort();
    let event = {
        let mut state = observed.borrow_mut();
        state.binding = None;
        state.sleep(false)
    };
    if let Some(event) = event {
        update(event);
    }
    drop((owners, managers, requests, properties));
}

async fn call(
    bus: &DBusConnection,
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
    args: &Variant,
    reply: &'static VariantTy,
) -> Option<Variant> {
    bus.call_future(
        Some(destination),
        path,
        interface,
        method,
        Some(args),
        Some(reply),
        DBusCallFlags::NO_AUTO_START,
        CALL_MS,
    )
    .await
    .ok()
}

fn value<T: glib::variant::FromVariant>(properties: &Properties, key: &str) -> Option<T> {
    properties.get(key)?.get()
}

// None means the candidate could not be verified. Some(None) is a
// positively identified nonmatching session.
async fn session(
    bus: &DBusConnection,
    owner: &str,
    path: &ObjectPath,
    uid: u32,
    display: u32,
) -> Option<Option<bool>> {
    let (props,) = call(
        bus,
        owner,
        path.as_str(),
        PROPERTIES,
        "GetAll",
        &(SESSION,).to_variant(),
        VariantTy::new("(a{sv})").unwrap(),
    )
    .await?
    .get::<(Properties,)>()?;
    let (actual_uid, _) = value::<(u32, ObjectPath)>(&props, "User")?;
    let ty = value::<String>(&props, "Type")?;
    let class = value::<String>(&props, "Class")?;
    let local = !value::<bool>(&props, "Remote")?;
    let state = value::<String>(&props, "State")?;
    let number = display_number(&value::<String>(&props, "Display")?);
    if actual_uid != uid
        || ty != "x11"
        || !matches!(class.as_str(), "user" | "user-early")
        || !local
        || number != Some(display)
        || state == "closing"
    {
        return Some(None);
    }
    value(&props, "LockedHint").map(Some)
}

async fn discover(bus: &DBusConnection, uid: u32, display: u32) -> Option<(Key, bool)> {
    let (owner,) = call(
        bus,
        BUS,
        "/org/freedesktop/DBus",
        BUS,
        "GetNameOwner",
        &(LOGIN,).to_variant(),
        VariantTy::new("(s)").unwrap(),
    )
    .await?
    .get::<(String,)>()?;
    if !gio::dbus_is_unique_name(&owner) {
        return None;
    }
    let pid_path = call(
        bus,
        &owner,
        MANAGER_PATH,
        MANAGER,
        "GetSessionByPID",
        &(std::process::id(),).to_variant(),
        VariantTy::new("(o)").unwrap(),
    )
    .await
    .and_then(|reply| reply.get::<(ObjectPath,)>())
    .map(|(path,)| path);
    if let Some(path) = &pid_path {
        if let Some(locked) = session(bus, &owner, path, uid, display).await? {
            return Some(((owner, path.clone()), locked));
        }
    }
    type Sessions = Vec<(String, u32, String, String, ObjectPath)>;
    let (sessions,) = call(
        bus,
        &owner,
        MANAGER_PATH,
        MANAGER,
        "ListSessions",
        &().to_variant(),
        VariantTy::new("(a(susso))").unwrap(),
    )
    .await?
    .get::<(Sessions,)>()?;
    let candidates: Vec<_> = sessions
        .into_iter()
        .filter(|(_, user, _, _, path)| *user == uid && Some(path) != pid_path.as_ref())
        .map(|(_, _, _, _, path)| path)
        .collect();
    if candidates.len() > 16 {
        return None;
    }
    let mut selected = None;
    for path in candidates {
        if let Some(locked) = session(bus, &owner, &path, uid, display).await? {
            if selected.is_some() {
                return None;
            }
            selected = Some((path, locked));
        }
    }
    selected.map(|(path, locked)| ((owner, path), locked))
}
