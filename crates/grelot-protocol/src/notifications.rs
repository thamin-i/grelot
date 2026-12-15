use super::{
    Dict, Error, Member, Result, decode,
    interface::{self, STANDARD},
};
use glib::{Variant, variant::ToVariant};

pub const NAME: &str = "org.freedesktop.Notifications";
pub const PATH: &str = "/org/freedesktop/Notifications";
pub fn introspection() -> String {
    interface::xml(NAME, STANDARD)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconMode {
    Multi,
    Static,
}
impl IconMode {
    pub fn capabilities(self) -> Vec<String> {
        let icon = match self {
            Self::Multi => "icon-multi",
            Self::Static => "icon-static",
        };
        [
            "actions",
            "action-icons",
            "body",
            "body-markup",
            "body-hyperlinks",
            "body-images",
            icon,
            "persistence",
            "sound",
        ]
        .map(String::from)
        .into()
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Multi => "multi",
            Self::Static => "static",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "multi" => Ok(Self::Multi),
            "static" => Ok(Self::Static),
            _ => Err(Error::InvalidArgs),
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}
/// Width, height, row stride, alpha, bits per sample, channel count, raw bytes.
/// Media validation and admission are separate from signature checking.
pub type Image = (i32, i32, i32, bool, i32, i32, Vec<u8>);

macro_rules! hints {
    ($($field:ident: $ty:ty = $key:literal),+ $(,)?) => {
        #[derive(Default, PartialEq)]
        pub struct Hints { $(pub $field: Option<$ty>),+ }

        impl Hints {
            fn parse(dict: &Dict) -> Self {
                Self {
                    $($field: dict.get($key).and_then(|v| decode::<$ty>(v).ok())),+
                }
            }

            fn encode(&self) -> Dict {
                let mut dict = Dict::new();
                $(
                    if let Some(value) = &self.$field {
                        dict.insert($key.into(), value.to_variant());
                    }
                )+
                dict
            }
        }
    }
}
hints! {
    action_icons: bool = "action-icons",
    category: String = "category",
    desktop_entry: String = "desktop-entry",
    image_data: Image = "image-data",
    legacy_image_data: Image = "image_data",
    image_path: String = "image-path",
    legacy_image_path: String = "image_path",
    icon_data: Image = "icon_data",
    resident: bool = "resident",
    sound_file: String = "sound-file",
    sound_name: String = "sound-name",
    suppress_sound: bool = "suppress-sound",
    transient: bool = "transient",
    x: i32 = "x",
    y: i32 = "y",
    urgency: u8 = "urgency",
    value: i32 = "value",
    synchronous: String = "synchronous",
    private_synchronous: String = "private-synchronous",
    canonical_tag: String = "x-canonical-private-synchronous",
    dunst_tag: String = "x-dunst-stack-tag",
}
impl Hints {
    pub fn urgency(&self) -> Urgency {
        match self.urgency {
            Some(0) => Urgency::Low,
            Some(2) => Urgency::Critical,
            _ => Urgency::Normal,
        }
    }
    pub fn progress(&self) -> Option<i32> {
        self.value.filter(|v| (0..=100).contains(v))
    }
    pub fn coordinates(&self) -> Option<(i32, i32)> {
        self.x.zip(self.y)
    }
    pub fn stack_tag(&self) -> Option<&str> {
        [
            &self.synchronous,
            &self.private_synchronous,
            &self.canonical_tag,
            &self.dunst_tag,
        ]
        .into_iter()
        .filter_map(|s| s.as_deref())
        .find(|s| !s.is_empty())
    }
}

#[derive(Default, PartialEq)]
pub struct Notification {
    pub app_name: String,
    pub replaces_id: u32,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<String>,
    pub hints: Hints,
    pub expire_timeout: i32,
}
impl Notification {
    /// Keep the exact key and first localized label from each complete pair.
    pub fn action_pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        let mut seen = std::collections::BTreeSet::new();
        self.actions.chunks_exact(2).filter_map(move |pair| {
            let key = pair[0].as_str();
            seen.insert(key).then_some((key, pair[1].as_str()))
        })
    }
}

pub enum Request {
    GetCapabilities,
    GetServerInformation,
    Notify(Box<Notification>),
    CloseNotification(u32),
}
impl Request {
    pub fn parse(member: &str, body: &Variant) -> Result<Self> {
        interface::check(STANDARD, member, body, false)?;
        Ok(match member {
            "GetCapabilities" => Self::GetCapabilities,
            "GetServerInformation" => Self::GetServerInformation,
            "CloseNotification" => Self::CloseNotification(body.child_get(0)),
            "Notify" => {
                let expire_timeout = body.child_get(7);
                if expire_timeout < -1 {
                    return Err(Error::InvalidArgs);
                }
                Self::Notify(Box::new(Notification {
                    app_name: body.child_get(0),
                    replaces_id: body.child_get(1),
                    app_icon: body.child_get(2),
                    summary: body.child_get(3),
                    body: body.child_get(4),
                    actions: body.child_get(5),
                    hints: Hints::parse(&body.child_get(6)),
                    expire_timeout,
                }))
            }
            _ => return Err(Error::UnknownMethod),
        })
    }
    pub fn encode(&self) -> Member {
        match self {
            Self::GetCapabilities => ("GetCapabilities", ().to_variant()),
            Self::GetServerInformation => ("GetServerInformation", ().to_variant()),
            Self::CloseNotification(id) => ("CloseNotification", (id,).to_variant()),
            Self::Notify(n) => (
                "Notify",
                (
                    &n.app_name,
                    n.replaces_id,
                    &n.app_icon,
                    &n.summary,
                    &n.body,
                    &n.actions,
                    n.hints.encode(),
                    n.expire_timeout,
                )
                    .to_variant(),
            ),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Reply {
    Capabilities(Vec<String>),
    ServerInformation(String, String, String, String),
    Id(u32),
    Closed,
}
impl Reply {
    pub fn server_information() -> Self {
        Self::ServerInformation(
            "Grelot".into(),
            "Thamin".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.3".into(),
        )
    }
    pub fn encode(&self) -> Variant {
        match self {
            Self::Capabilities(c) => (c,).to_variant(),
            Self::ServerInformation(a, b, c, d) => (a, b, c, d).to_variant(),
            Self::Id(id) => (id,).to_variant(),
            Self::Closed => ().to_variant(),
        }
    }
    pub fn parse(member: &str, v: &Variant) -> Result<Self> {
        Ok(match member {
            "GetCapabilities" => {
                let (c,) = decode(v)?;
                Self::Capabilities(c)
            }
            "GetServerInformation" => {
                let (a, b, c, d) = decode(v)?;
                Self::ServerInformation(a, b, c, d)
            }
            "Notify" => {
                let (id,) = decode(v)?;
                Self::Id(id)
            }
            "CloseNotification" => {
                decode::<()>(v)?;
                Self::Closed
            }
            _ => return Err(Error::UnknownMethod),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Reason {
    Expired = 1,
    Dismissed = 2,
    Closed = 3,
    Undefined = 4,
}
#[derive(PartialEq)]
pub enum Signal {
    NotificationClosed(u32, Reason),
    ActionInvoked(u32, String),
    ActivationToken(u32, String),
}
impl Signal {
    pub fn encode(&self) -> Member {
        match self {
            Self::NotificationClosed(id, r) => ("NotificationClosed", (id, *r as u32).to_variant()),
            Self::ActionInvoked(id, key) => ("ActionInvoked", (id, key).to_variant()),
            Self::ActivationToken(id, t) => ("ActivationToken", (id, t).to_variant()),
        }
    }
    pub fn parse(name: &str, v: &Variant) -> Result<Self> {
        interface::check(STANDARD, name, v, true)?;
        let id = v.child_get(0);
        Ok(match name {
            "NotificationClosed" => Self::NotificationClosed(
                id,
                match v.child_get::<u32>(1) {
                    1 => Reason::Expired,
                    2 => Reason::Dismissed,
                    3 => Reason::Closed,
                    4 => Reason::Undefined,
                    _ => return Err(Error::InvalidArgs),
                },
            ),
            "ActionInvoked" => Self::ActionInvoked(id, v.child_get(1)),
            "ActivationToken" => Self::ActivationToken(id, v.child_get(1)),
            _ => return Err(Error::UnknownMethod),
        })
    }
}
