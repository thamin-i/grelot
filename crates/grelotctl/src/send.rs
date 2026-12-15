use grelot_protocol::notifications as wire;
use grelotctl::{Category, DispatchError, Failure, Success, attempt};
use std::ffi::OsString;

pub fn run(args: &[OsString]) -> Result<Success, Failure> {
    let usage = Failure::Local(Category::Usage);
    let mut tag = None;
    let mut progress = None;
    let mut replaces = None;
    let mut text = Vec::new();
    let mut args = args.iter();
    let mut flags = true;
    while let Some(arg) = args.next() {
        let arg = arg.to_str().ok_or(Failure::Local(Category::Usage))?;
        let missing = || Failure::Local(Category::Usage);
        if flags && arg.starts_with("--") {
            match arg {
                "--" => flags = false,
                "--tag" if tag.is_none() => {
                    let value = args
                        .next()
                        .and_then(|v| v.to_str())
                        .filter(|v| !v.is_empty())
                        .ok_or_else(missing)?;
                    tag = Some(value.to_owned());
                }
                "--progress" if progress.is_none() => {
                    progress = Some(
                        args.next()
                            .and_then(|v| v.to_str())
                            .and_then(|v| v.parse::<i32>().ok())
                            .filter(|v| (0..=100).contains(v))
                            .ok_or_else(missing)?,
                    );
                }
                "--replaces-id" if replaces.is_none() => {
                    replaces = Some(
                        args.next()
                            .and_then(|v| v.to_str())
                            .and_then(|v| v.parse::<std::num::NonZeroU32>().ok())
                            .ok_or_else(missing)?
                            .get(),
                    );
                }
                _ => return Err(usage),
            }
        } else {
            text.push(arg);
        }
    }
    let (summary, body) = match text.as_slice() {
        [summary] => (*summary, ""),
        [summary, body] => (*summary, *body),
        _ => return Err(usage),
    };
    let (method, params) = wire::Request::Notify(Box::new(wire::Notification {
        app_name: "grelotctl".into(),
        summary: summary.into(),
        body: body.into(),
        replaces_id: replaces.unwrap_or(0),
        hints: wire::Hints {
            value: progress,
            dunst_tag: tag,
            ..Default::default()
        },
        expire_timeout: -1,
        ..wire::Notification::default()
    }))
    .encode();
    attempt(true, || {
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            .map_err(|_| DispatchError::BeforeDispatch)?;
        if connection.is_closed() {
            return Err(DispatchError::BeforeDispatch);
        }
        let reply = connection
            .call_sync(
                Some(wire::NAME),
                wire::PATH,
                wire::NAME,
                method,
                Some(&params),
                None,
                gio::DBusCallFlags::NONE,
                5000,
                gio::Cancellable::NONE,
            )
            .map_err(|error| {
                if let Some(name) = gio::DBusError::remote_error(&error) {
                    DispatchError::Rejected(Failure::standard_error(&name))
                } else {
                    DispatchError::ReplyLost
                }
            })?;
        match wire::Reply::parse(method, &reply) {
            Ok(wire::Reply::Id(id)) if id != 0 => Ok(Success::Sent(id)),
            _ => Err(DispatchError::Rejected(Failure::Local(Category::Failed))),
        }
    })
}
