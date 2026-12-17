//! Shared, side-effect-free configuration validation and XDG lookup.
#![forbid(unsafe_code)]
mod model;
mod rules;
pub use model::*;

use std::{
    collections::BTreeMap,
    env, fmt, fs,
    path::{Path, PathBuf},
};

fn xdg(root: Option<&Path>, home: Option<&Path>, fallback: &str, file: &str) -> Option<PathBuf> {
    let base = root
        .filter(|p| p.is_absolute())
        .map(Path::to_owned)
        .or_else(|| home.filter(|p| p.is_absolute()).map(|p| p.join(fallback)))?;
    Some(base.join("grelot").join(file))
}
pub fn config_path(root: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    xdg(root, home, ".config", "config.toml")
}
pub fn state_path(root: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    xdg(root, home, ".local/state", "pending.sqlite3")
}
pub fn current_config() -> Option<PathBuf> {
    config_path(
        env::var_os("XDG_CONFIG_HOME").as_deref().map(Path::new),
        env::var_os("HOME").as_deref().map(Path::new),
    )
}
pub fn current_state() -> Option<PathBuf> {
    state_path(
        env::var_os("XDG_STATE_HOME").as_deref().map(Path::new),
        env::var_os("HOME").as_deref().map(Path::new),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    Live,
    NextSend,
    Mixed,
    Recovery,
    Restart,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub line: usize,
    pub column: usize,
}
impl Location {
    fn at(source: &str, offset: usize) -> Self {
        let prefix = &source[..offset];
        Self {
            line: 1 + prefix.matches('\n').count(),
            column: 1 + prefix.rsplit('\n').next().unwrap_or("").chars().count(),
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Setting {
    pub timing: Timing,
    pub supplied: Option<Location>,
}
#[derive(Debug)]
pub struct Problem {
    missing: bool,
    path: PathBuf,
    setting: String,
    expected: &'static str,
    location: Option<Location>,
}
impl Problem {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn setting(&self) -> &str {
        &self.setting
    }
    pub fn expected(&self) -> &'static str {
        self.expected
    }
    pub fn location(&self) -> Option<Location> {
        self.location
    }
}
impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.path)?;
        if let Some(pos) = self.location {
            write!(f, ":{}:{}", pos.line, pos.column)?;
        }
        write!(
            f,
            " {} expected {}",
            self.setting.escape_debug(),
            self.expected
        )
    }
}
impl std::error::Error for Problem {}

struct Context<'a> {
    path: &'a Path,
    source: &'a str,
    fields: BTreeMap<String, Setting>,
}
impl Context<'_> {
    fn problem(&self, key: &str, expected: &'static str, location: Option<Location>) -> Problem {
        Problem {
            missing: false,
            path: self.path.into(),
            setting: key.into(),
            expected,
            location,
        }
    }
    // A syntax error may precede successful deserialization. Recover the
    // assignment name only when it matches the schema, never an input value.
    fn known_assignment(&self, pos: Location) -> Option<String> {
        let mut lines = self.source.lines();
        let mut section = "";
        for line in lines.by_ref().take(pos.line - 1) {
            if let Some(header) = line.trim_start().strip_prefix('[') {
                section = header.split_once(']')?.0.trim();
            }
        }
        let key = lines.next()?.split_once('=')?.0.trim();
        let path = if section.is_empty() {
            key.into()
        } else {
            format!("{section}.{key}")
        };
        let prefix = format!("{path}.");
        let schema = builtins();
        schema
            .fields
            .keys()
            .any(|k| k == &path || k.starts_with(&prefix))
            .then_some(path)
    }

    fn syntax(&self, error: toml::de::Error) -> Problem {
        let span = error.span();
        let pos = span.as_ref().map(|r| Location::at(self.source, r.start));
        // Never format the parser error. Even the message can contain the supplied value.
        if error.message().starts_with("unknown field") {
            let key = span.and_then(|r| self.source.get(r)).unwrap_or("");
            if !key.is_empty()
                && key.len() <= 128
                && key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            {
                return self.problem(key, "a known configuration key or table", pos);
            }
        }
        let key = pos.and_then(|location| self.known_assignment(location));
        self.problem(
            key.as_deref().unwrap_or("configuration"),
            "valid TOML with known settings and tables",
            pos,
        )
    }
}

pub struct Candidate {
    pub settings: Settings,
    pub fields: BTreeMap<String, Setting>,
}
pub fn builtins() -> Candidate {
    let mut ctx = Context {
        path: Path::new("config.toml"),
        source: "",
        fields: BTreeMap::new(),
    };
    let settings = Input::default()
        .resolve(&mut ctx)
        .expect("built-in settings");
    Candidate {
        settings,
        fields: ctx.fields,
    }
}

pub fn validate(path: &Path, source: &str) -> Result<Candidate, Problem> {
    let mut ctx = Context {
        path,
        source,
        fields: BTreeMap::new(),
    };
    let raw: Input = toml::from_str(source).map_err(|e| ctx.syntax(e))?;
    let mut settings = raw.resolve(&mut ctx)?;
    if let Some(directory) = path.parent() {
        for file in [
            &mut settings.sound.low_file,
            &mut settings.sound.normal_file,
            &mut settings.sound.critical_file,
        ]
        .into_iter()
        .flatten()
        {
            if file.is_relative() {
                *file = directory.join(&*file);
            }
        }
    }
    Ok(Candidate {
        settings,
        fields: ctx.fields,
    })
}
fn read(path: &Path) -> Result<Candidate, Problem> {
    let problem = |e: std::io::Error| Problem {
        missing: e.kind() == std::io::ErrorKind::NotFound,
        path: path.into(),
        setting: "configuration".into(),
        expected: if e.kind() == std::io::ErrorKind::NotFound {
            "an existing configuration file"
        } else {
            "a readable UTF-8 file"
        },
        location: None,
    };
    let metadata = fs::metadata(path).map_err(problem)?;
    if !metadata.is_file() {
        return Err(problem(std::io::ErrorKind::InvalidInput.into()));
    }
    let source = fs::read_to_string(path).map_err(problem)?;

    validate(path, &source)
}
pub fn load(path: Option<&Path>) -> Result<Candidate, Problem> {
    path.map_or_else(
        || {
            Err(Problem {
                missing: false,
                path: "config.toml".into(),
                setting: "configuration".into(),
                expected: "absolute XDG_CONFIG_HOME or HOME",
                location: None,
            })
        },
        read,
    )
}

pub enum Origin {
    ValidFile,
    Missing,
    Invalid(Problem),
}
pub struct Startup {
    pub candidate: Candidate,
    pub origin: Origin,
}
impl Startup {
    pub fn allows_retention_cleanup(&self) -> bool {
        matches!(self.origin, Origin::ValidFile)
    }
}
pub fn startup(path: Option<&Path>) -> Startup {
    match load(path) {
        Ok(candidate) => Startup {
            candidate,
            origin: Origin::ValidFile,
        },
        Err(e) => {
            let origin = if e.missing {
                Origin::Missing
            } else {
                Origin::Invalid(e)
            };
            Startup {
                candidate: builtins(),
                origin,
            }
        }
    }
}
