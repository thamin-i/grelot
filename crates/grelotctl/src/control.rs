use gio::{Cancellable, DBusCallFlags, DBusConnection};
use glib::variant::ToVariant;
use grelot_protocol::{
    control::{Endpoint, HoldId, Reply, Request, Scope, Target},
    notifications,
};
use grelotctl::{Category, DispatchError, Failure, Success, attempt};
use std::{
    ffi::OsString,
    fs::File,
    io::{BufRead, IsTerminal, Read, Write},
    num::NonZeroU32,
    time::{Duration, Instant},
};

const BUS: &str = "org.freedesktop.DBus";
const USAGE: Failure = Failure::Local(Category::Usage);

pub fn run(args: &[OsString], json: bool, mut err: &File) -> Result<Success, Failure> {
    let args: Vec<_> = args
        .iter()
        .map(|arg| arg.to_str().ok_or(USAGE))
        .collect::<Result<_, _>>()?;
    let request = match args.as_slice() {
        ["status"] => Request::GetStatus,
        ["pending"] => Request::OpenPending,
        ["reload"] => Request::Reload,
        ["lock"] => Request::Lock,
        ["unlock"] => Request::Unlock(hold()?),
        ["pending", "purge", "--yes"] => Request::PurgePending,
        ["pending", "purge"] => {
            if json || !err.is_terminal() || !std::io::stdin().is_terminal() {
                return Err(Failure::Local(Category::Confirmation));
            }
            write!(err, "Purge saved notifications? [y/N] ").map_err(io_failure)?;
            err.flush().map_err(io_failure)?;
            let mut answer = Vec::new();
            std::io::stdin()
                .lock()
                .take(16)
                .read_until(b'\n', &mut answer)
                .map_err(io_failure)?;
            if !matches!(
                std::str::from_utf8(&answer).ok().map(str::trim),
                Some("y" | "Y" | "yes" | "Yes")
            ) {
                return Err(Failure::Local(Category::Confirmation));
            }
            Request::PurgePending
        }
        ["focus", rest @ ..] => Request::Focus(selectors(rest, true)?),
        ["invoke", rest @ ..] => Request::InvokeDefault(selectors(rest, true)?),
        ["actions", rest @ ..] => Request::ShowActions(selectors(rest, true)?),
        ["expand", rest @ ..] => Request::ToggleExpand(selectors(rest, true)?),
        ["next", rest @ ..] => Request::Next(selectors(rest, false)?.scope),
        ["previous", rest @ ..] => Request::Previous(selectors(rest, false)?.scope),
        ["dismiss", rest @ ..] => {
            if rest.contains(&"--all") {
                let args: Vec<_> = rest.iter().copied().filter(|s| *s != "--all").collect();
                if args.len() + 1 != rest.len() {
                    return Err(USAGE);
                }
                Request::DismissAll(selectors(&args, false)?.scope)
            } else {
                Request::Dismiss(selectors(rest, true)?)
            }
        }
        _ => return Err(USAGE),
    };
    dispatch(request)
}

fn selectors(mut args: &[&str], id: bool) -> Result<Target, Failure> {
    let mut target = Target::default();
    while let [flag, value, rest @ ..] = args {
        match *flag {
            "--output"
                if target.scope.output.is_none()
                    && !value.is_empty()
                    && !value.starts_with("--") =>
            {
                target.scope = Scope {
                    output: Some((*value).into()),
                };
            }
            "--id" if id && target.id.is_none() => {
                target.id = Some(value.parse::<NonZeroU32>().map_err(|_| USAGE)?);
            }
            _ => return Err(USAGE),
        }
        args = rest;
    }
    if !args.is_empty() {
        return Err(USAGE);
    }
    Ok(target)
}

fn owner(bus: &DBusConnection, name: &str) -> Option<String> {
    bus.call_sync(
        Some(BUS),
        "/org/freedesktop/DBus",
        BUS,
        "GetNameOwner",
        Some(&(name,).to_variant()),
        None,
        DBusCallFlags::NO_AUTO_START,
        1000,
        Cancellable::NONE,
    )
    .ok()?
    .get::<(String,)>()
    .map(|(name,)| name)
    .filter(|name| gio::dbus_is_unique_name(name))
}

fn dispatch(request: Request) -> Result<Success, Failure> {
    let endpoint = Endpoint::configured().map_err(|_| Failure::Local(Category::Unavailable))?;
    let bus = gio::bus_get_sync(gio::BusType::Session, Cancellable::NONE)
        .map_err(|_| Failure::Local(Category::Unavailable))?;
    let unavailable = Failure::Local(Category::Unavailable);
    let daemon = owner(&bus, endpoint.name()).ok_or(unavailable)?;
    for name in [notifications::NAME, endpoint.name(), notifications::NAME] {
        if owner(&bus, name).as_deref() != Some(&daemon) {
            return Err(Failure::Local(Category::Unavailable));
        }
    }
    let (method, params) = request.encode();
    attempt(!request.read_only(), || {
        if bus.is_closed() {
            return Err(DispatchError::BeforeDispatch);
        }
        let reply = bus
            .call_sync(
                Some(&daemon),
                &endpoint.path(),
                endpoint.name(),
                method,
                Some(&params),
                None,
                DBusCallFlags::NO_AUTO_START,
                5000,
                Cancellable::NONE,
            )
            .map_err(|error| {
                gio::DBusError::remote_error(&error)
                    .map(|name| DispatchError::Rejected(Failure::remote(&endpoint, &name)))
                    .unwrap_or(DispatchError::ReplyLost)
            })?;
        Reply::parse(method, &reply)
            .map(Success::Control)
            .map_err(|_| DispatchError::Rejected(Failure::Local(Category::Unavailable)))
    })
}

fn io_failure(_: std::io::Error) -> Failure {
    Failure::Local(Category::Failed)
}

fn hold() -> Result<HoldId, Failure> {
    const MAX: usize = 1024;
    let input = std::io::stdin();
    if input.is_terminal() {
        return Err(USAGE);
    }
    let mut input = input.lock();
    let mut value = Vec::new();
    let mut bytes = [0; 256];
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if value.len() > MAX + 1 {
            return Err(USAGE);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(USAGE);
        }
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is initialized and stays alive through this blocking call.
        let ready = unsafe { libc::poll(&mut fd, 1, remaining.as_millis().max(1) as i32) };
        if ready == 0 {
            return Err(USAGE);
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io_failure(error));
        }
        match input.read(&mut bytes).map_err(io_failure)? {
            0 => break,
            n => value.extend_from_slice(&bytes[..n]),
        }
    }
    if value.last() == Some(&b'\n') {
        value.pop();
    }
    if value.len() > MAX {
        return Err(USAGE);
    }
    let value = String::from_utf8(value).map_err(|_| USAGE)?;
    HoldId::new(value).map_err(|_| USAGE)
}
