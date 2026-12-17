//! Bounded desktop metadata, icon-theme and sound-theme lookup.
use super::{Failure, Result, files, wire::ImageSpec};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

const METADATA: usize = 64 * 1024;
const LEVELS: usize = 16;
const CANDIDATES: usize = 64;
const DIRECTORIES: usize = 256;

#[derive(Clone, Debug)]
pub enum Source {
    Local(PathBuf),
    Theme(String),
    Desktop(String),
    Raw(Arc<Raw>),
}
#[derive(Clone)]
pub struct Raw {
    w: u32,
    h: u32,
    stride: usize,
    channels: usize,
    bytes: Vec<u8>,
}
impl std::fmt::Debug for Raw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RawImage")
    }
}

impl Raw {
    pub fn from_wire(raw: grelot_protocol::notifications::Image) -> Option<Self> {
        let (w, h, stride, alpha, bits, channels, bytes) = raw;
        let (w, h, stride) = (
            u32::try_from(w).ok()?,
            u32::try_from(h).ok()?,
            usize::try_from(stride).ok()?,
        );
        super::wire::canvas(w, h).ok()?;
        if bits != 8 || channels != if alpha { 4 } else { 3 } {
            return None;
        }
        let channels = channels as usize;
        let row = (w as usize).checked_mul(channels)?;
        if stride < row || bytes.len() < stride.checked_mul(h as usize - 1)?.checked_add(row)? {
            return None;
        }
        Some(Self {
            w,
            h,
            stride,
            channels,
            bytes,
        })
    }
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
    pub fn pixels(&self, spec: ImageSpec) -> Result<super::wire::Pixels> {
        let (w, h) = super::wire::scaled(self.w, self.h, spec);
        let len = usize::from(w) * usize::from(h) * 4;
        if len > super::IMAGE_BYTES {
            return Err(Failure::Limit);
        }
        let mut pixels = Vec::with_capacity(len);
        for y in 0..usize::from(h) {
            let row = y * self.h as usize / usize::from(h) * self.stride;
            for x in 0..usize::from(w) {
                let i = row + x * self.w as usize / usize::from(w) * self.channels;
                pixels.extend_from_slice(&self.bytes[i..i + 3]);
                pixels.push(if self.channels == 4 {
                    self.bytes[i + 3]
                } else {
                    255
                });
            }
        }
        Ok(super::wire::Pixels {
            width: w,
            height: h,
            frames: vec![(pixels, 100)],
        })
    }
}

pub fn image_source(value: &str, theme: bool) -> Option<Source> {
    if let Some(path) = files::local(value) {
        return Some(Source::Local(path));
    }
    (theme && files::name(value)).then(|| Source::Theme(value.into()))
}

#[derive(Clone, Debug)]
pub enum SoundSource {
    File(PathBuf),
    Event(String),
}

#[derive(Clone, Debug, Default)]
pub struct Sounds {
    pub sources: Vec<SoundSource>,
    pub profile: &'static str,
}
pub enum Choice {
    File(PathBuf),
    Silence,
}
type Ini = BTreeMap<String, BTreeMap<String, String>>;

fn ini(path: &Path) -> Option<Ini> {
    let (bytes, _) = files::read(path, METADATA).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut groups = Ini::new();
    let mut current = "";
    for line in text.lines().take(4096) {
        let line = line.trim();
        if let Some(group) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            current = group;
        } else if !line.starts_with(['#', ';']) {
            if let Some((key, value)) = line.split_once('=') {
                groups
                    .entry(current.into())
                    .or_default()
                    .entry(key.trim().into())
                    .or_insert_with(|| value.trim().into());
            }
        }
    }
    Some(groups)
}
fn get<'a>(file: &'a Ini, section: &str, key: &str) -> Option<&'a str> {
    file.get(section)?.get(key).map(String::as_str)
}
fn list(value: Option<&str>) -> impl Iterator<Item = &str> {
    value
        .into_iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn number(file: &Ini, section: &str, key: &str) -> Option<u32> {
    get(file, section, key)?
        .parse()
        .ok()
        .filter(|n: &u32| *n > 0 && *n <= 4096)
}
fn absolute_env(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| files::safe(p))
}

#[derive(Clone)]
pub struct Catalog {
    icon_roots: Vec<PathBuf>,
    sound_roots: Vec<PathBuf>,
    applications: Vec<PathBuf>,
    icon_theme: String,
    sound_theme: String,
    locales: Vec<String>,
}
impl Catalog {
    pub fn from_environment() -> Self {
        let home = absolute_env("HOME");
        let mut data = Vec::new();
        if let Some(user) =
            absolute_env("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/share")))
        {
            data.push(user);
        }
        let system = std::env::var_os("XDG_DATA_DIRS")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        data.extend(
            std::env::split_paths(&system)
                .filter(|p| files::safe(p))
                .take(15),
        );
        let config =
            absolute_env("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        let preference = |key: &str, fallback: &str| {
            config
                .as_ref()
                .and_then(|base| {
                    ["gtk-4.0", "gtk-3.0"].iter().find_map(|dir| {
                        let settings = ini(&base.join(dir).join("settings.ini"))?;
                        let name = get(&settings, "Settings", key)?;
                        files::name(name).then(|| name.to_owned())
                    })
                })
                .unwrap_or_else(|| fallback.to_owned())
        };
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .find_map(|key| std::env::var(key).ok().filter(|s| !s.is_empty()))
            .unwrap_or_default();
        let (locale, modifier) = locale
            .split_once('@')
            .map_or((locale.as_str(), None), |(locale, modifier)| {
                (locale, Some(modifier))
            });
        let base = locale.split('.').next().unwrap_or("");
        let language = base.split('_').next().unwrap_or("");
        let regional = modifier.map(|modifier| format!("{base}@{modifier}"));
        let mut locales = Vec::new();
        for part in regional.as_deref().into_iter().chain([base, language, "C"]) {
            if files::name(part) && !locales.iter().any(|existing| existing == part) {
                locales.push(part.into());
            }
        }
        let mut icon_roots = Vec::new();
        if let Some(home) = &home {
            icon_roots.push(home.join(".icons"));
        }
        icon_roots.extend(data.iter().map(|p| p.join("icons")));
        Self {
            icon_roots,
            sound_roots: data.iter().map(|p| p.join("sounds")).collect(),
            applications: data.iter().map(|p| p.join("applications")).collect(),
            icon_theme: preference("gtk-icon-theme-name", "Adwaita"),
            sound_theme: preference("gtk-sound-theme-name", "freedesktop"),
            locales,
        }
    }

    fn themes(
        roots: &[PathBuf],
        start: &str,
        default: &str,
        section: &str,
    ) -> Vec<(String, Option<Ini>)> {
        fn visit(
            roots: &[PathBuf],
            theme: &str,
            section: &str,
            level: usize,
            seen: &mut BTreeSet<String>,
            order: &mut Vec<(String, Option<Ini>)>,
        ) {
            if level >= LEVELS
                || order.len() >= LEVELS
                || !files::name(theme)
                || !seen.insert(theme.into())
            {
                return;
            }
            let file = roots
                .iter()
                .find_map(|root| ini(&root.join(theme).join("index.theme")));
            let inherits: Vec<_> = list(file.as_ref().and_then(|f| get(f, section, "Inherits")))
                .take(LEVELS)
                .map(String::from)
                .collect();
            order.push((theme.into(), file));
            for parent in inherits {
                visit(roots, &parent, section, level + 1, seen, order);
            }
        }
        let mut seen = BTreeSet::new();
        let mut order = Vec::new();
        visit(roots, start, section, 0, &mut seen, &mut order);
        if !seen.contains(default) {
            if order.len() == LEVELS {
                order.pop();
            }
            visit(roots, default, section, 0, &mut seen, &mut order);
        }
        order
    }

    pub fn desktop_icon(&self, entry: &str) -> Option<Source> {
        if !files::name(entry) || entry.ends_with(".desktop") {
            return None;
        }
        for base in &self.applications {
            let path = base.join(format!("{entry}.desktop"));
            if let Some(file) = ini(&path) {
                if get(&file, "Desktop Entry", "Hidden") == Some("true") {
                    return None;
                }
                let icon = get(&file, "Desktop Entry", "Icon")?;
                return image_source(icon, true);
            }
        }
        None
    }

    pub fn icons(&self, name: &str, size: u16, scale: u16) -> Vec<PathBuf> {
        if !files::name(name) {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for (theme, config) in
            Self::themes(&self.icon_roots, &self.icon_theme, "hicolor", "Icon Theme")
        {
            let Some(config) = config else { continue };
            let section = "Icon Theme";
            let mut found = Vec::new();
            for (index, directory) in list(get(&config, section, "Directories"))
                .chain(list(get(&config, section, "ScaledDirectories")))
                .take(DIRECTORIES)
                .enumerate()
            {
                if !files::relative(directory) {
                    continue;
                }
                let Some(nominal) = number(&config, directory, "Size") else {
                    continue;
                };
                let directory_scale = number(&config, directory, "Scale").unwrap_or(1);
                let (min, max) = match get(&config, directory, "Type") {
                    Some("Scalable") => (
                        number(&config, directory, "MinSize").unwrap_or(nominal),
                        number(&config, directory, "MaxSize").unwrap_or(nominal),
                    ),
                    Some("Fixed") => (nominal, nominal),
                    _ => {
                        let margin = number(&config, directory, "Threshold").unwrap_or(2);
                        (nominal.saturating_sub(margin), nominal + margin)
                    }
                };
                if max < min {
                    continue;
                }
                let target = u32::from(size) * u32::from(scale);
                let min = min * directory_scale;
                let max = max * directory_scale;
                let distance = min.saturating_sub(target).max(target.saturating_sub(max));
                found.push((
                    (distance, directory_scale.abs_diff(u32::from(scale)), index),
                    directory,
                ));
            }
            found.sort_unstable_by_key(|(score, _)| *score);
            for (_, directory) in found {
                for root in &self.icon_roots {
                    for ext in ["png", "svg", "jpg", "jpeg", "gif"] {
                        let path = root
                            .join(&theme)
                            .join(directory)
                            .join(format!("{name}.{ext}"));
                        if files::regular(&path) {
                            matches.push(path);
                        }
                        if matches.len() >= CANDIDATES {
                            return matches;
                        }
                    }
                }
            }
        }
        for root in self
            .icon_roots
            .iter()
            .map(PathBuf::as_path)
            .chain([Path::new("/usr/share/pixmaps")])
        {
            for ext in ["png", "svg", "jpg", "gif"] {
                let path = root.join(format!("{name}.{ext}"));
                if files::regular(&path) {
                    matches.push(path);
                }
                if matches.len() >= CANDIDATES {
                    return matches;
                }
            }
        }
        matches
    }

    pub fn sounds(&self, name: &str, profile: &str) -> Vec<Choice> {
        if !files::name(name) {
            return Vec::new();
        }
        let themes = Self::themes(
            &self.sound_roots,
            &self.sound_theme,
            "freedesktop",
            "Sound Theme",
        );
        let mut choices = Vec::new();
        let mut current = name;
        for _ in 0..16 {
            for (theme, config) in &themes {
                let mut directories = Vec::new();
                if let Some(config) = config {
                    directories.extend(
                        list(get(config, "Sound Theme", "Directories"))
                            .take(DIRECTORIES)
                            .filter(|directory| *directory == "." || files::relative(directory))
                            .map(|directory| {
                                (
                                    directory,
                                    get(config, directory, "OutputProfile").unwrap_or(""),
                                )
                            }),
                    );
                }
                if directories.is_empty() {
                    directories.push(("stereo", "stereo"));
                }
                let requested = (!profile.is_empty() && profile != "stereo").then_some(profile);
                for profile in requested.into_iter().chain(["stereo", ""]) {
                    for (directory, _) in directories.iter().filter(|(_, value)| *value == profile)
                    {
                        for root in &self.sound_roots {
                            for locale in self.locales.iter().map(String::as_str).chain([""]) {
                                let mut folder = root.join(theme).join(directory);
                                if !locale.is_empty() {
                                    folder.push(locale);
                                }
                                if add_sound(&folder, current, &mut choices) {
                                    return choices;
                                }
                            }
                        }
                    }
                }
            }
            for root in &self.sound_roots {
                if add_sound(root, current, &mut choices) {
                    return choices;
                }
            }
            let Some((prefix, _)) = current.rsplit_once('-') else {
                break;
            };
            current = prefix;
        }
        choices
    }
}
fn add_sound(folder: &Path, name: &str, choices: &mut Vec<Choice>) -> bool {
    if files::regular(&folder.join(format!("{name}.disabled"))) {
        choices.push(Choice::Silence);
        return true;
    }
    for ext in ["oga", "ogg", "wav"] {
        let path = folder.join(format!("{name}.{ext}"));
        if files::regular(&path) {
            choices.push(Choice::File(path));
        }
        if choices.len() >= CANDIDATES {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pixels_allow_padding_without_reading_past_the_final_row() {
        let rgb = (
            2,
            2,
            8,
            false,
            8,
            3,
            vec![255, 0, 0, 0, 255, 0, 0, 0, 0, 0, 255, 255, 255, 255],
        );
        let raw = Raw::from_wire(rgb.clone()).unwrap();
        let spec = ImageSpec {
            width: 2,
            height: 2,
            multi: true,
        };
        assert_eq!(
            raw.pixels(spec).unwrap().frames,
            [(
                vec![
                    255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255
                ],
                100
            )]
        );
        let rgba = Raw::from_wire((1, 1, 7, true, 8, 4, vec![50, 100, 150, 55])).unwrap();
        assert_eq!(
            rgba.pixels(spec).unwrap().frames,
            [(vec![50, 100, 150, 55], 100)]
        );
        for malformed in [
            (0, 2, 8, false, 8, 3, rgb.6.clone()),
            (2, 2, 5, false, 8, 3, rgb.6.clone()),
            (2, 2, 8, true, 8, 3, rgb.6.clone()),
            (2, 2, 8, false, 16, 3, rgb.6.clone()),
            (i32::MAX, i32::MAX, i32::MAX, true, 8, 4, vec![]),
            (2, 2, 8, false, 8, 3, rgb.6[..13].to_vec()),
        ] {
            assert!(Raw::from_wire(malformed).is_none());
        }
    }
}
