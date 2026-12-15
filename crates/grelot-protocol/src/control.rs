use super::{
    Dict, Error, Member, Result, decode,
    interface::{self, CONTROL},
    notifications::IconMode,
};
use glib::{Variant, variant::ToVariant};
use std::{collections::BTreeMap, num::NonZeroU32};

pub struct Endpoint(String);
impl Endpoint {
    pub fn configured() -> Result<Self> {
        Self::new(option_env!("GRELOT_CONTROL_OWNER").unwrap_or("grelot_development"))
    }

    pub fn new(owner: &str) -> Result<Self> {
        let name = format!("io.github.{owner}.Grelot.Control1");
        if owner.is_empty()
            || owner.as_bytes()[0].is_ascii_digit()
            || name.len() > 255
            || !owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(Error::InvalidArgs);
        }
        Ok(Self(name))
    }
    pub fn name(&self) -> &str {
        &self.0
    }
    pub fn path(&self) -> String {
        format!("/{}", self.0.replace('.', "/"))
    }
    pub fn introspection(&self) -> String {
        interface::xml(self.name(), CONTROL)
    }
}

#[derive(Default, PartialEq)]
pub struct Scope {
    pub output: Option<String>,
}
#[derive(Default, PartialEq)]
pub struct Target {
    pub scope: Scope,
    pub id: Option<NonZeroU32>,
}
impl Target {
    fn parse(body: &Variant, allow_id: bool) -> Result<Self> {
        let mut target = Self::default();
        // Inspect entries in wire order. Conversion to a map would erase duplicates.
        for pair in body.child_value(0).iter() {
            let val: Variant = pair.child_get(1);
            match pair.child_value(0).str() {
                Some("id") if allow_id && target.id.is_none() => {
                    target.id = Some(NonZeroU32::new(decode(&val)?).ok_or(Error::InvalidArgs)?);
                }
                Some("output") if target.scope.output.is_none() => {
                    let name: String = decode(&val)?;
                    if name.is_empty() {
                        return Err(Error::InvalidArgs);
                    }
                    target.scope.output = Some(name);
                }
                _ => return Err(Error::InvalidArgs),
            }
        }
        Ok(target)
    }
}
impl Scope {
    fn encode(&self, id: Option<NonZeroU32>) -> Variant {
        let mut dict = Dict::new();
        if let Some(output) = &self.output {
            dict.insert("output".into(), output.to_variant());
        }
        if let Some(id) = id {
            dict.insert("id".into(), id.get().to_variant());
        }
        (dict,).to_variant()
    }
}

#[derive(PartialEq)]
pub struct HoldId(String);
impl HoldId {
    pub fn new(id: String) -> Result<Self> {
        if id.is_empty() || id.contains(['\n', '\r', '\0']) {
            return Err(Error::InvalidArgs);
        }
        Ok(Self(id))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
#[derive(PartialEq)]
pub enum Request {
    Focus(Target),
    Dismiss(Target),
    InvokeDefault(Target),
    ShowActions(Target),
    ToggleExpand(Target),
    Next(Scope),
    Previous(Scope),
    DismissAll(Scope),
    OpenPending,
    PurgePending,
    Lock,
    LockWithId(HoldId),
    CheckHold(HoldId),
    Unlock(HoldId),
    GetStatus,
    Reload,
}
impl Request {
    pub fn parse(name: &str, v: &Variant) -> Result<Self> {
        interface::check(CONTROL, name, v, false)?;
        let target = || Target::parse(v, true);
        let scope = || Target::parse(v, false).map(|t| t.scope);
        let hold = || HoldId::new(v.child_get(0));
        Ok(match name {
            "Focus" => Self::Focus(target()?),
            "Dismiss" => Self::Dismiss(target()?),
            "InvokeDefault" => Self::InvokeDefault(target()?),
            "ShowActions" => Self::ShowActions(target()?),
            "ToggleExpand" => Self::ToggleExpand(target()?),
            "Next" => Self::Next(scope()?),
            "Previous" => Self::Previous(scope()?),
            "DismissAll" => Self::DismissAll(scope()?),
            "OpenPending" => Self::OpenPending,
            "PurgePending" if v.child_get::<bool>(0) => Self::PurgePending,
            "PurgePending" => return Err(Error::ConfirmationRequired),
            "Lock" => Self::Lock,
            "LockWithId" => Self::LockWithId(hold()?),
            "CheckHold" => Self::CheckHold(hold()?),
            "Unlock" => Self::Unlock(hold()?),
            "GetStatus" => Self::GetStatus,
            "Reload" => Self::Reload,
            _ => return Err(Error::UnknownMethod),
        })
    }
    pub fn encode(&self) -> Member {
        match self {
            Self::Focus(t) => ("Focus", t.scope.encode(t.id)),
            Self::Dismiss(t) => ("Dismiss", t.scope.encode(t.id)),
            Self::InvokeDefault(t) => ("InvokeDefault", t.scope.encode(t.id)),
            Self::ShowActions(t) => ("ShowActions", t.scope.encode(t.id)),
            Self::ToggleExpand(t) => ("ToggleExpand", t.scope.encode(t.id)),
            Self::Next(s) => ("Next", s.encode(None)),
            Self::Previous(s) => ("Previous", s.encode(None)),
            Self::DismissAll(s) => ("DismissAll", s.encode(None)),
            Self::OpenPending => ("OpenPending", ().to_variant()),
            Self::PurgePending => ("PurgePending", (true,).to_variant()),
            Self::Lock => ("Lock", ().to_variant()),
            Self::LockWithId(h) => ("LockWithId", (h.as_str(),).to_variant()),
            Self::CheckHold(h) => ("CheckHold", (h.as_str(),).to_variant()),
            Self::Unlock(h) => ("Unlock", (h.as_str(),).to_variant()),
            Self::GetStatus => ("GetStatus", ().to_variant()),
            Self::Reload => ("Reload", ().to_variant()),
        }
    }
    pub fn read_only(&self) -> bool {
        matches!(self, Self::CheckHold(_) | Self::GetStatus)
    }
}

#[derive(PartialEq)]
pub enum HoldState {
    Pending,
    Active,
    Absent,
}
impl HoldState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Absent => "absent",
        }
    }
}
#[derive(PartialEq, Debug, Clone, Copy)]
pub struct IconChange {
    pub active: IconMode,
    pub requested: IconMode,
}
pub const ICON_KEY: &str = "behavior.icon_mode";
type Changes = BTreeMap<String, (Variant, Variant)>;
fn changes(change: Option<IconChange>) -> Changes {
    change
        .map(|c| {
            Changes::from([(
                ICON_KEY.into(),
                (
                    c.active.as_str().to_variant(),
                    c.requested.as_str().to_variant(),
                ),
            )])
        })
        .unwrap_or_default()
}
fn icon(map: &Changes) -> Result<Option<IconChange>> {
    map.get(ICON_KEY)
        .map(|(a, b)| {
            Ok(IconChange {
                active: IconMode::parse(&decode::<String>(a)?)?,
                requested: IconMode::parse(&decode::<String>(b)?)?,
            })
        })
        .transpose()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub revision: u64,
    pub locked: bool,
    pub pending_open: bool,
    pub visible_count: u32,
    pub waiting_count: u32,
    pub retained_count: u32,
    pub pending_count: u64,
    pub restart_pending: Option<IconChange>,
}
impl Status {
    fn encode(&self) -> Variant {
        let snapshot = BTreeMap::from([
            ("locked", self.locked.to_variant()),
            ("pending_open", self.pending_open.to_variant()),
            ("visible_count", self.visible_count.to_variant()),
            ("waiting_count", self.waiting_count.to_variant()),
            ("retained_count", self.retained_count.to_variant()),
            ("pending_count", self.pending_count.to_variant()),
            (
                "restart_pending",
                changes(self.restart_pending).to_variant(),
            ),
        ]);
        (self.revision, snapshot).to_variant()
    }
    fn parse(v: &Variant) -> Result<Self> {
        let (revision, d): (u64, Dict) = decode(v)?;
        let field = |key: &str| d.get(key).ok_or(Error::InvalidArgs);
        Ok(Self {
            revision,
            locked: decode(field("locked")?)?,
            pending_open: decode(field("pending_open")?)?,
            visible_count: decode(field("visible_count")?)?,
            waiting_count: decode(field("waiting_count")?)?,
            retained_count: decode(field("retained_count")?)?,
            pending_count: decode(field("pending_count")?)?,
            restart_pending: icon(&decode(field("restart_pending")?)?)?,
        })
    }
}
#[derive(PartialEq, Debug)]
pub struct Reload {
    pub applied: Vec<String>,
    pub restart_pending: Option<IconChange>,
}
#[derive(PartialEq)]
pub enum Reply {
    Done,
    Dismissed(u32),
    Removed(u64),
    Locked(HoldId),
    Hold(HoldState),
    Status(Status),
    Reload(Reload),
}
impl Reply {
    pub fn encode(&self) -> Variant {
        match self {
            Self::Done => ().to_variant(),
            Self::Dismissed(n) => (n,).to_variant(),
            Self::Removed(n) => (n,).to_variant(),
            Self::Locked(h) => (h.as_str(),).to_variant(),
            Self::Hold(s) => (s.as_str(),).to_variant(),
            Self::Status(s) => s.encode(),
            Self::Reload(r) => (&r.applied, changes(r.restart_pending)).to_variant(),
        }
    }
    pub fn parse(name: &str, v: &Variant) -> Result<Self> {
        Ok(match name {
            "DismissAll" => {
                let (n,) = decode(v)?;
                Self::Dismissed(n)
            }
            "PurgePending" => {
                let (n,) = decode(v)?;
                Self::Removed(n)
            }
            "Lock" | "LockWithId" => {
                let (h,) = decode(v)?;
                Self::Locked(HoldId::new(h)?)
            }
            "CheckHold" => {
                let (s,): (String,) = decode(v)?;
                Self::Hold(match s.as_str() {
                    "pending" => HoldState::Pending,
                    "active" => HoldState::Active,
                    "absent" => HoldState::Absent,
                    _ => return Err(Error::InvalidArgs),
                })
            }
            "GetStatus" => Self::Status(Status::parse(v)?),
            "Reload" => {
                let (applied, map) = decode(v)?;
                Self::Reload(Reload {
                    applied,
                    restart_pending: icon(&map)?,
                })
            }
            "Focus" | "Dismiss" | "InvokeDefault" | "ShowActions" | "ToggleExpand" | "Next"
            | "Previous" | "OpenPending" | "Unlock" => {
                decode::<()>(v)?;
                Self::Done
            }
            _ => return Err(Error::UnknownMethod),
        })
    }
}
#[derive(PartialEq, Debug)]
pub struct StatusChanged(pub u64);
impl StatusChanged {
    pub fn encode(&self) -> Member {
        ("StatusChanged", (self.0,).to_variant())
    }
    pub fn parse(name: &str, v: &Variant) -> Result<Self> {
        interface::check(CONTROL, name, v, true)?;
        Ok(Self(v.child_get(0)))
    }
}
