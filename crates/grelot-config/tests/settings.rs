use grelot_config::{Candidate, Origin, Problem, config_path, startup, state_path, validate};
use std::{collections::BTreeMap, fs, path::Path};
fn parse(s: &str) -> Result<Candidate, Problem> {
    validate(Path::new("config.toml"), s)
}
const SAMPLE: &str = include_str!("../../../tests/fixtures/defaults.toml");
const CASES: &str = include_str!("../../../tests/fixtures/settings.txt");

#[test]
fn reference_defaults() {
    let builtins = parse("").unwrap();
    let sample = parse(SAMPLE).unwrap();
    assert_eq!(sample.settings, builtins.settings);
    assert_eq!(sample.fields.len(), 110);
    assert_eq!(
        sample
            .fields
            .values()
            .filter(|v| v.supplied.is_some())
            .count(),
        88
    );
    assert!(builtins.fields.values().all(|v| v.supplied.is_none()));
    let theme = builtins.settings.theme;
    assert_eq!(theme.critical.accent_width, 6);
    assert_eq!(theme.critical.border, "#f87171");
    assert_eq!(theme.low.accent, "#94a3b8");
    assert!(builtins.settings.progress.foreground.is_none());
    assert!(builtins.settings.progress.background.is_none());
}
fn samples(kind: &str) -> (Vec<String>, Vec<String>) {
    let values = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match kind {
        "bool" => (values(&["true", "false"]), values(&["0"])),
        "volume" => (
            values(&["0", "1", "0.1", "1.0"]),
            values(&["-0.1", "1.01", "inf", "nan"]),
        ),
        "color" => (
            values(&["'#Ab0cf0'"]),
            values(&["'red'", "'#ffffff00'", "'#abcdex'"]),
        ),
        "font" => (
            values(&["'a 6'", "'Sans Serif 72'"]),
            values(&["' 6'", "'Sans 5'", "'Sans 73'", "'Sans'"]),
        ),
        "event" => (
            values(&["''", "'message'"]),
            values(&["'/tmp/file'", "'..'"]),
        ),
        "sound-path" => (
            values(&["''", "'sounds/clip.wav'", "'/custom/soft tone.ogg'"]),
            values(&["'../clip.wav'", "'file:///tmp/clip.wav'"]),
        ),
        "output" => (
            values(&["'focused'", "'DP-1'", "'primary'", "'pointer'"]),
            values(&["''"]),
        ),
        "schemes" => (
            values(&["[]", "['https']", "['http','https']"]),
            values(&["['file']", "[1]"]),
        ),
        "keys" => (
            values(&["[]", "['j','Shift+Tab']"]),
            values(&["['']", "['Shift+']", "[1]"]),
        ),
        range if range.contains(':') => {
            let (lo, hi) = range.split_once(':').unwrap();
            let mut good = vec![lo.into()];
            let mut bad = vec![(lo.parse::<i64>().unwrap() - 1).to_string(), "1.5".into()];
            if !hi.is_empty() {
                good.push(hi.into());
                bad.push((hi.parse::<i64>().unwrap() + 1).to_string());
            }
            (good, bad)
        }
        choices => {
            assert!(choices.contains(','));
            (
                choices.split(',').map(|s| format!("'{s}'")).collect(),
                values(&["'invalid'"]),
            )
        }
    }
}

#[test]
fn every_setting() {
    let mut fields = parse("").unwrap().fields;
    let mut counts = BTreeMap::new();
    for row in CASES.lines() {
        let parts: Vec<_> = row.split_whitespace().collect();
        let [key, when, kind] = parts[..] else {
            panic!("bad fixture")
        };
        let spec = fields.remove(key).unwrap();
        assert_eq!(format!("{:?}", spec.timing), when, "{key}");
        *counts.entry(when).or_insert(0) += 1;
        let extra = match key {
            "layout.max_width" => "layout.min_width=200",
            "layout.min_width" => "layout.max_width=4096",
            "limits.max_notifications" => "limits.reserved_critical_notifications=0",
            "limits.max_payload_memory_mib" => "limits.reserved_critical_memory_mib=0",
            _ => "",
        };
        let (good, mut bad) = samples(kind);
        bad.push(if kind == "bool" { "'true'" } else { "true" }.into());
        for v in &good {
            let config = parse(&format!("{key}={v}\n{extra}")).unwrap();
            assert!(config.fields[key].supplied.is_some());
        }
        for v in &bad {
            let err = parse(&format!("{key}={v}\n{extra}")).err().expect(key);
            assert_eq!(err.setting(), key);
            assert_eq!(err.location().unwrap().column, key.len() + 2);
        }
        println!(
            "SETTING {key} {when} valid={} rejected={}",
            good.len(),
            bad.len()
        );
    }
    assert!(fields.is_empty());
    assert_eq!(
        counts,
        BTreeMap::from([
            ("Live", 94),
            ("NextSend", 13),
            ("Mixed", 1),
            ("Recovery", 1),
            ("Restart", 1)
        ])
    );
}

#[test]
fn precedence_and_atomic_rejection() {
    let t = parse(
        "theme.accent_width=4\ntheme.urgency.low.accent_width=8\ntheme.show_urgency_label=false",
    )
    .unwrap()
    .settings
    .theme;
    assert_eq!(
        (
            t.low.accent_width,
            t.normal.accent_width,
            t.critical.accent_width
        ),
        (8, 4, 4)
    );
    assert!(!t.critical.show_urgency_label);
    for bad in [
        "[unknown]",
        "[theme.urgency.high]",
        "[theme.urgency.low.urgency]",
        "layout.miss=1",
        "layout=[]",
        "layout=1",
        "theme.urgency=[]",
        "layout.min_width=421",
        "layout.max_width=200",
        "limits.max_notifications=10",
        "limits.reserved_critical_memory_mib=64",
        "limits.max_payload_memory_mib=1",
        "limits.reserved_critical_notifications=1001",
        "theme.accent_width=0\ntheme.urgency.normal.accent_width=4",
        "layout.margin=2\nlayout.margin=3",
        "[sound]\nvolume='PRIVATE'",
        "[config]\nauto_reload='PRIVATE'",
        "layout.width='PRIVATE",
    ] {
        let err = parse(&format!("pending.persistent=true\n{bad}"))
            .err()
            .expect(bad);
        assert!(err.location().is_some(), "{bad}");
        assert!(!err.to_string().contains("PRIVATE"));
    }
}
#[test]
fn per_urgency_sound_settings_are_accepted_by_offline_validation() {
    let candidate = validate(
        Path::new("/custom/config/grelot/config.toml"),
        "sound.prefer='configured'\nsound.normal_file='sounds/Töne soft.ogg'",
    )
    .unwrap();
    assert_eq!(
        candidate
            .settings
            .changed_paths(&parse("").unwrap().settings),
        ["sound.normal_file", "sound.prefer"],
    );
    for key in ["sound.prefer", "sound.normal_file"] {
        assert_eq!(
            candidate.fields[key].timing,
            grelot_config::Timing::NextSend
        );
    }
}

#[test]
fn sound_paths_use_the_effective_config_directory_and_validate_spelling() {
    let home = Some(Path::new("/user"));
    for (root, expected) in [
        (None, "/user/.config/grelot/sounds/Töne soft.ogg"),
        (
            Some(Path::new("")),
            "/user/.config/grelot/sounds/Töne soft.ogg",
        ),
        (
            Some(Path::new("relative")),
            "/user/.config/grelot/sounds/Töne soft.ogg",
        ),
        (
            Some(Path::new("/elsewhere")),
            "/elsewhere/grelot/sounds/Töne soft.ogg",
        ),
    ] {
        let file = config_path(root, home).unwrap();
        let candidate = validate(
            &file,
            "sound.low_file=''\nsound.normal_file='sounds/Töne soft.ogg'\nsound.critical_file='/custom/./urgent.wav'",
        )
        .unwrap();
        let sound = candidate.settings.sound;
        assert_eq!(sound.low_file, None);
        assert_eq!(sound.normal_file.as_deref(), Some(Path::new(expected)));
        assert_eq!(
            sound.critical_file.as_deref(),
            Some(Path::new("/custom/urgent.wav"))
        );
    }

    let boundary = "é".repeat(512);
    assert!(parse(&format!("sound.normal_file='{boundary}'")).is_ok());
    let over = format!("sound.normal_file='{boundary}x'");
    assert_eq!(parse(&over).err().unwrap().setting(), "sound.normal_file");
    for spelling in [
        "'/'",
        "'.'",
        "'//host/tone.wav'",
        "'sounds/../tone.wav'",
        "'file:tone.wav'",
        "'https://host/tone.wav'",
        "'~/tone.wav'",
        "'$HOME/tone.wav'",
        "'a\\b.wav'",
        "\"a\\u0000.wav\"",
    ] {
        let error = parse(&format!("sound.normal_file={spelling}"))
            .err()
            .unwrap();
        assert_eq!(error.setting(), "sound.normal_file", "{spelling}");
        assert!(error.location().is_some());
    }
}

#[test]
fn paths_and_startup() {
    let home = Some(Path::new("/user"));
    for root in [None, Some(Path::new("")), Some(Path::new("relative"))] {
        assert_eq!(
            config_path(root, home).unwrap(),
            Path::new("/user/.config/grelot/config.toml")
        );
        assert_eq!(
            state_path(root, home).unwrap(),
            Path::new("/user/.local/state/grelot/pending.sqlite3")
        );
    }
    assert_eq!(
        state_path(home, None).unwrap(),
        Path::new("/user/grelot/pending.sqlite3")
    );
    assert_eq!(
        config_path(home, None).unwrap(),
        Path::new("/user/grelot/config.toml")
    );
    assert!(config_path(None, None).is_none());
    let dir = std::env::temp_dir().join(format!("grelot-config-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let file = dir.join("config.toml");
    let start = || startup(Some(&file));
    assert!(matches!(start().origin, Origin::Missing));
    assert!(!start().allows_retention_cleanup());
    for bytes in [&b"layout.margin=999"[..], &[0xff]] {
        fs::write(&file, bytes).unwrap();
        assert!(matches!(start().origin, Origin::Invalid(_)));
        assert!(!start().allows_retention_cleanup());
        assert_eq!(start().candidate.settings, parse("").unwrap().settings);
    }
    fs::write(&file, SAMPLE).unwrap();
    assert!(start().allows_retention_cleanup());
    fs::remove_file(file).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn syntax_diagnostics_identify_fields_without_displaying_values() {
    for source in [
        "[layout]\nmargin='PRIVATE",
        "layout.margin = PRIVATE",
        "layout.margin = 'PRIVATE'",
    ] {
        let e = parse(source).err().unwrap();
        assert_eq!(e.setting(), "layout.margin");
        assert!(!e.to_string().contains("PRIVATE"));
        assert!(e.location().is_some());
    }
    let unknown = parse("[theme.urgency.low]\nmisspelled = 'PRIVATE'")
        .err()
        .unwrap();
    assert_eq!(unknown.setting(), "misspelled");
    assert!(!unknown.to_string().contains("PRIVATE"));
}
