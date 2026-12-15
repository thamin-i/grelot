//! Shared argument descriptions for introspection and strict input checks.
use super::{Error, Result};
use glib::Variant;
type Arguments = &'static [(&'static str, &'static str)];
pub struct Description {
    pub name: &'static str,
    pub input: Arguments,
    pub output: Option<Arguments>,
}

macro_rules! method {
    ($name:literal, [$($in:ident:$ty:literal),*], [$($out:ident:$ret:literal),*])=>{
        Description{name:$name,input:&[$((stringify!($in),$ty)),*],output:Some(&[$((stringify!($out),$ret)),*])}
    }
}
macro_rules! signal {
    ($name:literal, $($field:ident:$ty:literal),+)=>{
        Description{name:$name,input:&[$((stringify!($field),$ty)),+],output:None}
    }
}
pub const STANDARD: &[Description] = &[
    method!("GetCapabilities", [], [capabilities: "as"]),
    method!("GetServerInformation", [], [name: "s", vendor: "s", version: "s", spec_version: "s"]),
    method!(
        "Notify",
        [
            app_name: "s", replaces_id: "u", app_icon: "s", summary: "s",
            body: "s", actions: "as", hints: "a{sv}", expire_timeout: "i"
        ],
        [id: "u"]
    ),
    method!("CloseNotification", [id: "u"], []),
    signal!("NotificationClosed", id: "u", reason: "u"),
    signal!("ActionInvoked", id: "u", action_key: "s"),
    signal!("ActivationToken", id: "u", activation_token: "s"),
];
pub const CONTROL: &[Description] = &[
    method!("Focus", [target: "a{sv}"], []),
    method!("Dismiss", [target: "a{sv}"], []),
    method!("InvokeDefault", [target: "a{sv}"], []),
    method!("ShowActions", [target: "a{sv}"], []),
    method!("ToggleExpand", [target: "a{sv}"], []),
    method!("Next", [scope: "a{sv}"], []),
    method!("Previous", [scope: "a{sv}"], []),
    method!("DismissAll", [scope: "a{sv}"], [dismissed: "u"]),
    method!("OpenPending", [], []),
    method!("PurgePending", [confirmed: "b"], [removed: "t"]),
    method!("Lock", [], [hold_id: "s"]),
    method!("LockWithId", [hold_id: "s"], [hold_id: "s"]),
    method!("CheckHold", [hold_id: "s"], [state: "s"]),
    method!("Unlock", [hold_id: "s"], []),
    method!("GetStatus", [], [revision: "t", snapshot: "a{sv}"]),
    method!("Reload", [], [applied: "as", restart_pending: "a{s(vv)}"]),
    signal!("StatusChanged", revision: "t"),
];

pub fn signature(args: Arguments) -> String {
    let mut s = String::from("(");
    for (_, ty) in args {
        s.push_str(ty);
    }
    s.push(')');
    s
}

pub(crate) fn check(
    items: &[Description],
    member: &str,
    body: &Variant,
    signal: bool,
) -> Result<()> {
    let desc = items
        .iter()
        .find(|d| d.name == member && d.output.is_none() == signal)
        .ok_or(Error::UnknownMethod)?;
    if body.type_().as_str() != signature(desc.input) {
        return Err(Error::InvalidArgs);
    }
    Ok(())
}

pub(crate) fn xml(name: &str, items: &[Description]) -> String {
    let mut xml = format!(r#"<node><interface name="{name}">"#);
    for d in items {
        let kind = if d.output.is_some() {
            "method"
        } else {
            "signal"
        };
        xml += &format!(r#"<{kind} name="{}">"#, d.name);
        let direction = if d.output.is_some() { "in" } else { "out" };
        for (dir, args) in [(direction, d.input), ("out", d.output.unwrap_or_default())] {
            for (field, ty) in args {
                xml += &format!(r#"<arg name="{field}" type="{ty}" direction="{dir}"/>"#);
            }
        }
        xml += &format!("</{kind}>");
    }
    xml + "</interface></node>"
}
