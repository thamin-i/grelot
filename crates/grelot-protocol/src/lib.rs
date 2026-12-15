//! Wire contracts only. Each body is a GDBus argument tuple, including ().
#![forbid(unsafe_code)]
use glib::{
    Variant,
    variant::{FromVariant, StaticVariantType, ToVariant},
};
use std::collections::BTreeMap;

pub mod control;
pub mod interface;
pub mod notifications;

type Dict = BTreeMap<String, Variant>;
pub type Result<T> = std::result::Result<T, Error>;
pub type Member = (&'static str, Variant);

fn decode<T: FromVariant + StaticVariantType>(v: &Variant) -> Result<T> {
    if !v.is::<T>() {
        return Err(Error::InvalidArgs);
    }
    v.get().ok_or(Error::InvalidArgs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidArgs,
    StaleReplacement,
    UnknownClose,
    LimitsExceeded,
    UnknownMethod,
    AccessDenied,
    NoTarget,
    UnknownOutput,
    Locked,
    ActionUnavailable,
    ConfirmationRequired,
    InvalidConfig,
    StorageFailed,
}
impl Error {
    pub fn name(self, endpoint: &control::Endpoint) -> String {
        let custom = |suffix: &str| format!("{}.Error.{suffix}", endpoint.name());
        match self {
            Self::UnknownClose => "org.freedesktop.Notifications.Error.UnknownNotification".into(),
            Self::StaleReplacement | Self::InvalidArgs => {
                "org.freedesktop.DBus.Error.InvalidArgs".into()
            }
            Self::LimitsExceeded => "org.freedesktop.DBus.Error.LimitsExceeded".into(),
            Self::AccessDenied => "org.freedesktop.DBus.Error.AccessDenied".into(),
            Self::UnknownMethod => "org.freedesktop.DBus.Error.UnknownMethod".into(),
            Self::NoTarget => custom("NoTarget"),
            Self::UnknownOutput => custom("UnknownOutput"),
            Self::Locked => custom("Locked"),
            Self::ActionUnavailable => custom("ActionUnavailable"),
            Self::ConfirmationRequired => custom("ConfirmationRequired"),
            Self::InvalidConfig => custom("InvalidConfig"),
            Self::StorageFailed => custom("StorageFailed"),
        }
    }

    pub fn message(self) -> Option<&'static str> {
        Some(match self {
            Self::UnknownClose => return None,
            Self::InvalidArgs => "Invalid arguments.",
            Self::StaleReplacement => "replaces_id does not identify a live notification.",
            Self::LimitsExceeded => "Notification capacity exceeded.",
            Self::AccessDenied => "Access denied.",
            Self::UnknownMethod => "Unknown method.",
            Self::NoTarget => "No eligible target.",
            Self::UnknownOutput => "Unknown output.",
            Self::Locked => "Session is locked.",
            Self::ActionUnavailable => "Action is unavailable.",
            Self::ConfirmationRequired => "Confirmation is required.",
            Self::InvalidConfig => "Invalid configuration.",
            Self::StorageFailed => "Storage operation failed.",
        })
    }

    pub fn reply(self, endpoint: &control::Endpoint, call: &gio::DBusMessage) -> gio::DBusMessage {
        let msg = gio::DBusMessage::new();
        msg.set_message_type(gio::DBusMessageType::Error);
        msg.set_destination(call.sender().as_deref());
        msg.set_reply_serial(call.serial());
        msg.set_error_name(&self.name(endpoint));
        if let Some(text) = self.message() {
            msg.set_body(&(text,).to_variant());
        }
        msg
    }
}
