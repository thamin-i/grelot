use std::path::{Component, Path, PathBuf};
use toml::Value;

pub(super) struct Rule<T> {
    pub expected: &'static str,
    pub parse: fn(&Value) -> Option<T>,
}
pub(super) const BOOL: Rule<bool> = Rule {
    expected: "a boolean",
    parse: Value::as_bool,
};
pub(super) fn integer<const MIN: i64, const MAX: i64>(expected: &'static str) -> Rule<u64> {
    Rule {
        expected,
        parse: |v| {
            v.as_integer()
                .filter(|n| (MIN..=MAX).contains(n))
                .map(|n| n as u64)
        },
    }
}
pub(super) fn count() -> Rule<u64> {
    integer::<0, { i64::MAX }>("an integer >= 0")
}
pub(super) fn positive() -> Rule<u64> {
    integer::<1, { i64::MAX }>("an integer >= 1")
}
pub(super) fn width() -> Rule<u64> {
    integer::<200, 4096>("an integer from 200 to 4096")
}

fn text(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
}
pub(super) const OUTPUT: Rule<String> = Rule {
    expected: "a nonempty output name",
    parse: |v| text(v).map(String::from),
};
pub(super) const EVENT: Rule<String> = Rule {
    expected: "a sound theme event name or an empty string",
    parse: |v| {
        let s = v.as_str()?;
        (s.is_empty()
            || (text(v).is_some() && !s.contains(['/', '\\']) && !matches!(s, "." | "..")))
        .then(|| s.to_owned())
    },
};
pub(super) const SOUND_FILE: Rule<Option<PathBuf>> = Rule {
    expected: "a local audio path up to 1024 UTF-8 bytes or an empty string",
    parse: |v| {
        let value = v.as_str()?;
        if value.is_empty() {
            return Some(None);
        }
        let uri = value.split_once(':').is_some_and(|(scheme, _)| {
            let mut bytes = scheme.bytes();
            bytes
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic())
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
        });
        let path = Path::new(value);
        (value.len() <= 1024
            && !value.starts_with("//")
            && !value.starts_with(['~', '$'])
            && !value.contains('\\')
            && !value.chars().any(char::is_control)
            && !uri
            && path.file_name().is_some()
            && !path.components().any(|part| part == Component::ParentDir))
        .then(|| Some(path.to_owned()))
    },
};
pub(super) const FONT: Rule<String> = Rule {
    expected: "a font family and point size from 6 to 72",
    parse: |v| {
        let s = text(v)?.trim();
        let (family, size) = s.rsplit_once(char::is_whitespace)?;
        (!family.trim().is_empty() && (6.0..=72.0).contains(&size.parse::<f64>().ok()?))
            .then(|| s.to_owned())
    },
};
pub(super) const COLOR: Rule<String> = Rule {
    expected: "a quoted #RRGGBB color",
    parse: |v| {
        let s = v.as_str()?.strip_prefix('#')?;
        (s.len() == 6 && s.bytes().all(|c| c.is_ascii_hexdigit())).then(|| format!("#{s}"))
    },
};
pub(super) const OPTIONAL_COLOR: Rule<Option<String>> = Rule {
    expected: COLOR.expected,
    parse: |v| (COLOR.parse)(v).map(Some),
};
pub(super) const VOLUME: Rule<f64> = Rule {
    expected: "a number from 0 to 1",
    parse: |v| {
        v.as_float()
            .or_else(|| v.as_integer().map(|i| i as f64))
            .filter(|n| (0.0..=1.0).contains(n))
    },
};
pub(super) const SCHEMES: Rule<Vec<String>> = Rule {
    expected: "an array containing only https or http",
    parse: |v| {
        v.as_array()?
            .iter()
            .map(|s| {
                s.as_str()
                    .filter(|s| matches!(*s, "http" | "https"))
                    .map(String::from)
            })
            .collect()
    },
};
pub(super) const KEYS: Rule<Vec<String>> = Rule {
    expected: "an array of keys or key combinations",
    parse: |v| {
        v.as_array()?
            .iter()
            .map(|entry| {
                let s = text(entry)?;
                (s == "+" || s.split('+').all(|part| !part.trim().is_empty())).then(|| s.to_owned())
            })
            .collect()
    },
};
