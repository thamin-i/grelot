use super::{
    Context, Location, Problem, Setting,
    Timing::{self, *},
    rules::*,
};
use serde::Deserialize;
use std::path::PathBuf;
use toml::{Spanned, Value};

type Field = Option<Spanned<Value>>;
impl Context<'_> {
    fn field<T>(
        &mut self,
        group: &str,
        name: &str,
        input: &Field,
        rule: Rule<T>,
        fallback: T,
        timing: Timing,
    ) -> Result<T, Problem> {
        let path = format!("{group}.{name}");
        let supplied = input
            .as_ref()
            .map(|v| Location::at(self.source, v.span().start));
        let value = match input {
            Some(v) => (rule.parse)(v.get_ref())
                .ok_or_else(|| self.problem(&path, rule.expected, supplied))?,
            None => fallback,
        };
        self.fields.insert(path, Setting { timing, supplied });
        Ok(value)
    }

    fn conflict(&self, first: &str, other: &str, expected: &'static str) -> Problem {
        let key = if self.fields[first].supplied.is_some() {
            first
        } else {
            other
        };
        self.problem(key, expected, self.fields[key].supplied)
    }
}

macro_rules! choice {
    ($name:ident, $($variant:ident=$s:literal),+) => {
        #[derive(Clone,Copy,Debug,PartialEq,Eq)]
        pub enum $name{$($variant),+}
        impl $name{
            const RULE:Rule<Self>=Rule{
                expected:concat!("one of", $(" ",$s),+),
                parse:|v|match v.as_str()?{$($s=>Some(Self::$variant),)+ _=>None}
            };
        }
    }
}
choice!(
    Position,
    TopLeft = "top-left",
    TopRight = "top-right",
    BottomLeft = "bottom-left",
    BottomRight = "bottom-right"
);
choice!(
    Order,
    Oldest = "oldest-first",
    Newest = "newest-first",
    Urgency = "urgency-first"
);
choice!(Width, Fixed = "fixed", Content = "content", Stack = "stack");
choice!(
    Transition,
    None = "none",
    Fade = "fade",
    Slide = "slide",
    FadeSlide = "fade-slide"
);
choice!(Easing, EaseOut = "ease-out", Linear = "linear");
choice!(
    Fullscreen,
    CriticalOnly = "critical-only",
    Show = "show",
    Suppress = "suppress"
);
choice!(
    Hover,
    Always = "always",
    DefaultOnly = "default-only",
    Never = "never"
);
choice!(
    Fallback,
    Expand = "expand",
    Dismiss = "dismiss",
    None = "none"
);
choice!(IconMode, Multi = "multi", Static = "static");
choice!(
    Confirmation,
    Conditional = "conditional",
    Always = "always",
    Never = "never"
);
choice!(OnOpen, Smart = "smart", Keep = "keep", Dismiss = "dismiss");
choice!(
    SoundMode,
    Sender = "sender",
    Urgency = "urgency",
    Off = "off"
);
choice!(
    SoundPreference,
    Sender = "sender",
    Configured = "configured"
);
choice!(
    Replace,
    Changed = "changed",
    Never = "never",
    Always = "always",
    Cooldown = "cooldown"
);
choice!(
    RecoveryMode,
    Summary = "summary",
    Silent = "silent",
    ReplayCritical = "replay-critical"
);
choice!(
    Target,
    NewestFocused = "newest-focused",
    OldestFocused = "oldest-focused",
    NewestGlobal = "newest-global",
    OldestGlobal = "oldest-global",
    HighestUrgency = "highest-urgency"
);

// Each declaration generates a strict Serde input table and a resolved public
// table. Keep omission distinct from explicitly supplying the built-in value.
macro_rules! settings {
    ($($group:ident: $raw:ident => $table:ident {
        $($name:ident: $ty:ty = $default:expr, $rule:expr, $when:ident;)+
    })+) => {
        $(
            #[derive(Default, Deserialize)]
            #[serde(default, deny_unknown_fields)]
            struct $raw { $($name: Field),+ }
            #[derive(Debug, PartialEq)]
            pub struct $table { $(pub $name: $ty),+ }
        )+
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub(super) struct Input {
            #[serde(deserialize_with = "table")]
            theme: RawTheme,
            $(#[serde(deserialize_with = "table")] $group: $raw),+
        }
        #[derive(Debug, PartialEq)]
        pub struct Settings { pub theme: Theme, $(pub $group: $table),+ }

        impl Settings {
            /// Paths whose resolved values changed, including inherited theme values.
            pub fn changed_paths(&self, previous: &Self) -> Vec<String> {
                let mut changed = Vec::new();
                $($(
                    if self.$group.$name != previous.$group.$name {
                        changed.push(concat!(stringify!($group), ".", stringify!($name)).into());
                    }
                )+)+
                self.theme.changes(&previous.theme, &mut changed);
                changed.sort_unstable();
                changed
            }
        }

        impl Input {
            pub(super) fn resolve(&self, c: &mut Context<'_>) -> Result<Settings, Problem> {
                let settings = Settings {
                    theme: self.theme.resolve(c)?,
                    $(
                        $group: $table {
                            $(
                                $name: c.field(
                                    stringify!($group), stringify!($name), &self.$group.$name,
                                    $rule, $default, $when,
                                )?,
                            )+
                        },
                    )+
                };
                settings.check(c)?;
                Ok(settings)
            }
        }
    }
}

settings! {
    config: RawConfig => Config {
        auto_reload: bool = true, BOOL, Live;
        reload_debounce_ms: u64 = 250, count(), Live;
    }
    layout: RawLayout => Layout {
        output: String = "focused".into(), OUTPUT, NextSend;
        position: Position = Position::TopRight, Position::RULE, Live;
        stack_order: Order = Order::Oldest, Order::RULE, Live;
        margin: u64 = 16, integer::<0, 256>("an integer from 0 to 256"), Live;
        gap: u64 = 10, integer::<0, 256>("an integer from 0 to 256"), Live;
        padding: u64 = 12, count(), Live;
        icon_size: u64 = 32, positive(), Live;
        width_mode: Width = Width::Fixed, Width::RULE, Live;
        width: u64 = 420, width(), Live;
        min_width: u64 = 240, width(), Live;
        max_width: u64 = 420, width(), Live;
        max_height: u64 = 320, integer::<96, 4096>("an integer from 96 to 4096"), Live;
        max_body_lines: u64 = 4, positive(), Live;
        expanded_max_height: u64 = 600, positive(), Live;
        max_visible_actions: u64 = 3, positive(), Live;
    }
    compatibility: RawCompatibility => Compatibility {
        stack_tags: bool = true, BOOL, NextSend;
    }
    progress: RawProgress => Progress {
        enabled: bool = true, BOOL, Live;
        height: u64 = 6, positive(), Live;
        corner_radius: u64 = 3, count(), Live;
        foreground: Option<String> = None, OPTIONAL_COLOR, Live;
        background: Option<String> = None, OPTIONAL_COLOR, Live;
        show_percentage: bool = true, BOOL, Live;
        animate: bool = true, BOOL, Live;
        animation_duration_ms: u64 = 100, count(), Live;
    }
    animation: RawAnimation => Animation {
        enabled: bool = true, BOOL, Live;
        appear: Transition = Transition::FadeSlide, Transition::RULE, Live;
        dismiss: Transition = Transition::Fade, Transition::RULE, Live;
        appear_duration_ms: u64 = 150, count(), Live;
        dismiss_duration_ms: u64 = 100, count(), Live;
        reposition_duration_ms: u64 = 150, count(), Live;
        expand_duration_ms: u64 = 150, count(), Live;
        slide_distance: u64 = 12, count(), Live;
        easing: Easing = Easing::EaseOut, Easing::RULE, Live;
    }
    behavior: RawBehavior => Behavior {
        default_timeout_ms: u64 = 5000, integer::<1, 2147483647>("an integer from 1 to 2147483647"), NextSend;
        critical_respect_timeout: bool = false, BOOL, NextSend;
        fullscreen: Fullscreen = Fullscreen::CriticalOnly, Fullscreen::RULE, Live;
        pause_on_hover: Hover = Hover::Always, Hover::RULE, Live;
        body_click_fallback: Fallback = Fallback::Expand, Fallback::RULE, Live;
        max_visible: u64 = 5, integer::<1, 20>("an integer from 1 to 20"), Live;
        icon_mode: IconMode = IconMode::Multi, IconMode::RULE, Restart;
    }
    links: RawLinks => Links {
        auto_detect: bool = true, BOOL, Live;
        confirmation: Confirmation = Confirmation::Conditional, Confirmation::RULE, Live;
        on_open: OnOpen = OnOpen::Smart, OnOpen::RULE, Live;
        allowed_schemes: Vec<String> = vec!["https".into(), "http".into()], SCHEMES, Live;
    }
    sound: RawSound => Sound {
        mode: SoundMode = SoundMode::Sender, SoundMode::RULE, Mixed;
        volume: f64 = 0.75, VOLUME, Live;
        on_replace: Replace = Replace::Changed, Replace::RULE, NextSend;
        cooldown_ms: u64 = 2000, positive(), NextSend;
        low: String = String::new(), EVENT, NextSend;
        normal: String = "message-new-instant".into(), EVENT, NextSend;
        critical: String = "dialog-warning".into(), EVENT, NextSend;
        prefer: SoundPreference = SoundPreference::Sender, SoundPreference::RULE, NextSend;
        low_file: Option<PathBuf> = None, SOUND_FILE, NextSend;
        normal_file: Option<PathBuf> = None, SOUND_FILE, NextSend;
        critical_file: Option<PathBuf> = None, SOUND_FILE, NextSend;
    }
    pending: RawPending => Pending {
        persistent: bool = false, BOOL, Live;
        recovery: RecoveryMode = RecoveryMode::Summary, RecoveryMode::RULE, Recovery;
        max_age_hours: u64 = 168, count(), Live;
        max_saved_items: u64 = 1000, count(), Live;
    }
    keyboard: RawKeyboard => Keyboard {
        default_target: Target = Target::NewestFocused, Target::RULE, Live;
        next: Vec<String> = vec!["j".into(), "Down".into()], KEYS, Live;
        previous: Vec<String> = vec!["k".into(), "Up".into()], KEYS, Live;
        next_control: Vec<String> = vec!["Tab".into()], KEYS, Live;
        previous_control: Vec<String> = vec!["Shift+Tab".into()], KEYS, Live;
        activate: Vec<String> = vec!["Enter".into()], KEYS, Live;
        expand: Vec<String> = vec!["Space".into()], KEYS, Live;
        dismiss: Vec<String> = vec!["Delete".into()], KEYS, Live;
        exit: Vec<String> = vec!["Escape".into()], KEYS, Live;
    }
    limits: RawLimits => Limits {
        max_notifications: u64 = 1000, positive(), Live;
        max_payload_memory_mib: u64 = 64, positive(), Live;
        reserved_critical_notifications: u64 = 10, count(), Live;
        reserved_critical_memory_mib: u64 = 2, count(), Live;
    }
}
impl Settings {
    fn check(&self, c: &Context<'_>) -> Result<(), Problem> {
        if self.layout.min_width > self.layout.max_width {
            return Err(c.conflict(
                "layout.min_width",
                "layout.max_width",
                "min_width <= max_width",
            ));
        }
        let limits = &self.limits;
        if limits.reserved_critical_notifications >= limits.max_notifications {
            return Err(c.conflict(
                "limits.reserved_critical_notifications",
                "limits.max_notifications",
                "reserved_critical_notifications < max_notifications",
            ));
        }
        if limits.reserved_critical_memory_mib >= limits.max_payload_memory_mib {
            return Err(c.conflict(
                "limits.reserved_critical_memory_mib",
                "limits.max_payload_memory_mib",
                "reserved_critical_memory_mib < max_payload_memory_mib",
            ));
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Overrides {
    #[serde(deserialize_with = "table")]
    low: RawStyle,
    #[serde(deserialize_with = "table")]
    normal: RawStyle,
    #[serde(deserialize_with = "table")]
    critical: RawStyle,
}
#[derive(Debug, PartialEq)]
pub struct Theme {
    global: Style,
    pub low: Style,
    pub normal: Style,
    pub critical: Style,
}

macro_rules! styles {
    ($($key:ident: $ty:ty, $rule:expr, [$low:expr, $normal:expr, $critical:expr];)+) => {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct RawTheme {
            #[serde(deserialize_with = "table")]
            urgency: Overrides,
            $($key: Field),+
        }
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct RawStyle { $($key: Field),+ }
        #[derive(Debug, PartialEq)]
        pub struct Style { $(pub $key: $ty),+ }

        impl Theme {
            fn changes(&self, previous: &Self, changed: &mut Vec<String>) {
                for (prefix, current, previous) in [
                    ("theme", &self.global, &previous.global),
                    ("theme.urgency.low", &self.low, &previous.low),
                    ("theme.urgency.normal", &self.normal, &previous.normal),
                    ("theme.urgency.critical", &self.critical, &previous.critical),
                ] {
                    $(
                        if current.$key != previous.$key {
                            changed.push(format!("{prefix}.{}", stringify!($key)));
                        }
                    )+
                }
            }
        }

        impl RawTheme {
            fn resolve(&self, c: &mut Context<'_>) -> Result<Theme, Problem> {
                // Validate even a global setting masked by three local overrides.
                $(
                    let $key = c.field("theme", stringify!($key), &self.$key, $rule, $normal, Live)?;
                )+
                let mut style = |group: &str, raw: &RawStyle, index: usize| -> Result<Style, Problem> {
                    Ok(Style {
                        $(
                            $key: {
                                let fallback = if self.$key.is_some() {
                                    $key.clone()
                                } else {
                                    let defaults: [$ty; 3] = [$low, $normal, $critical];
                                    defaults[index].clone()
                                };
                                c.field(group, stringify!($key), &raw.$key, $rule, fallback, Live)?
                            },
                        )+
                    })
                };
                Ok(Theme {
                    low: style("theme.urgency.low", &self.urgency.low, 0)?,
                    normal: style("theme.urgency.normal", &self.urgency.normal, 1)?,
                    critical: style("theme.urgency.critical", &self.urgency.critical, 2)?,
                    global: Style { $($key),+ },
                })
            }
        }
    }
}
styles! {
    background: String, COLOR, ["#20242b".into(), "#20242b".into(), "#20242b".into()];
    text: String, COLOR, ["#e6e8eb".into(), "#e6e8eb".into(), "#e6e8eb".into()];
    border: String, COLOR, ["#3a414b".into(), "#3a414b".into(), "#f87171".into()];
    accent: String, COLOR, ["#94a3b8".into(), "#89b4fa".into(), "#f87171".into()];
    font: String, FONT, ["sans-serif 10".into(), "sans-serif 10".into(), "sans-serif 10".into()];
    corner_radius: u64, integer::<0, 64>("an integer from 0 to 64"), [10, 10, 10];
    border_width: u64, integer::<0, 16>("an integer from 0 to 16"), [1, 1, 1];
    accent_width: u64, positive(), [2, 4, 6];
    show_urgency_label: bool, BOOL, [false, false, true];
}

// A derived struct also accepts positional arrays. Settings tables require keys.
fn table<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(d: D) -> Result<T, D::Error> {
    struct Named<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Named<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a configuration table")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Named(std::marker::PhantomData))
}
