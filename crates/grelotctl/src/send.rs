use grelot_protocol::notifications as wire;
use grelotctl::{Category, DispatchError, Failure, Success, attempt};
use std::ffi::OsString;

pub fn run(args: &[OsString]) -> Result<Success, Failure> {
    let usage = Failure::Local(Category::Usage);
    let (summary, body) = match args {
        [summary] => (summary.to_str(), Some("")),
        [summary, body] => (summary.to_str(), body.to_str()),
        _ => return Err(usage),
    };
    let (Some(summary), Some(body)) = (summary, body) else {
        return Err(usage);
    };
    let (method, params) = wire::Request::Notify(Box::new(wire::Notification {
        app_name: "grelotctl".into(),
        summary: summary.into(),
        body: body.into(),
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
