"""Independent, versioned inventory. One key per variant and target."""
from pathlib import Path
import csv
from itertools import product
import re
import hashlib
import tomllib

HERE = Path(__file__).resolve().parent
TARGETS = ("debian13", "ubuntu26.04")
CASES = tomllib.loads((HERE / "cases.toml").read_text())


# Supplement the stable base cases without changing their identifiers.
# Each installed probe has one primary obligation, even when it also
# supplies observations for other sound requirements.
AUDIO_CASES = (
    ("S06", "relative_urgency_file_plays_on_first_display", ""),
    ("S02", "urgency_tone_mapping_preference_and_suppression", ""),
    ("S07", "unusable_configured_files_leave_toasts_and_sender_audio_available", ""),
    ("S05", "configured_sound_stops_on_hold_and_skips_playback_without_audio", ""),
    ("S11", "configured_audio_shares_mixed_media_capacity", ""),
    ("S09", "configured_audio_obeys_replacement_policies", ""),
    ("S08", "reload_applies_sound_selection_to_new_revisions", "False-"),
    ("S08", "reload_applies_sound_selection_to_new_revisions", "True-"),
)


def installed_audio():
    for case, name, parameter in AUDIO_CASES:
        for backend in ("pulseaudio", "pipewire"):
            yield case, f"test_{name}[{parameter}{backend}]"


def audio_probes():
    for _, name in installed_audio():
        for phase in ("setup", "call", "teardown"):
            yield [name, phase, "passed"]


def sound_obligations():
    for case, name in installed_audio():
        yield case, "installed/" + name
    # These require independent observations beyond a passing test count.
    yield "S01", "legacy-modes-and-defaults"
    yield "S03", "sender-first-fallback-order"
    yield "S04", "configured-first-fallback-order"
    yield "S06", "config-roots-and-path-limits"
    yield "S09", "confirmed-start-boundary"
    yield "S10", "first-display-and-stale-results"
    yield "S12", "shipped-guide-and-sample"
    yield "S12", "rc4-config-and-pending-rollback"


def settings():
    for section, keys in CASES["settings"].items():
        for key in keys:
            yield f"{section}.{key}"
        if section == "theme":
            for key in keys:
                for urgency in ("low", "normal", "critical"):
                    yield f"theme.urgency.{urgency}.{key}"


def scenarios():
    """Each expansion inherits the complete observations in its frozen case."""
    for line in (HERE / "variants.txt").read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        case, *axes = line.split()
        if case.startswith("N10") or case == "P03b":
            axes.append("pulse,pipewire-pulse")
        for parts in product(*(axis.split(",") for axis in axes)):
            yield case, "/".join(parts)
    for path in settings():
        for check in ("valid", "bounds", "wrong-type", "timing"):
            yield "P09h", f"{path}/{check}"
    for capability in CASES["capabilities"]:
        for name in ("multi", "static"):
            if not capability.startswith("icon-") or capability == f"icon-{name}":
                yield "N02a", f"capability/{name}/{capability}"
    for hint in CASES["hints"]:
        for kind in ("valid", "mistyped"):
            yield "N09a", f"hint/{hint}/{kind}"
    for category in CASES["categories"]:
        yield "N09a", f"category/{category}"
    for name in CASES["methods"]:
        yield "P08", f"method/{name}"
    for code in range(10):
        for mode in ("text", "json"):
            yield "P08", f"exit/{code}/{mode}"


def obligations():
    for family in dict.fromkeys(case[:3] for case in CASES["cases"]):
        yield "section7", family
    for code, numbers in CASES["verification"].items():
        if code != "follow-up":
            yield code, "verification"
        for index in numbers:
            yield code, f"line-{index}"
    for layer in ("unit", "lifecycle", "wire", "headless", "desktop", "visual", "release-rehearsal", "matrix"):
        yield "T17", layer
    yield from sound_obligations()


def inventory():
    return [(target, case, variant) for target in TARGETS for case, variant in [*scenarios(), *obligations()]]


def reconcile(required, attempts, digest, evidence_root):
    """Check a single candidate. Preserve all attempts outside this function."""
    expected = set(required)
    if not expected or len(expected) != len(required) or not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("invalid inventory or candidate")
    seen = set()
    gaps = []
    for row in attempts:
        key = (row["target"], row["case"], row["variant"])
        if key in seen or key not in expected:
            raise ValueError("duplicate or unknown result")
        seen.add(key)
        path = (evidence_root / row.get("evidence", "")).resolve()
        if not (row.get("status") == "passed" and row.get("digest") == digest
                and row.get("fixture_ready") is True and not row.get("skipped")
                and all(row.get(k) for k in ("expected", "observed", "fixture", "client", "toolchain", "revision"))
                and path.is_relative_to(evidence_root.resolve()) and path.is_file()
                and path.stat().st_size and hashlib.sha256(path.read_bytes()).hexdigest() == row.get("sha256")):
            gaps.append(key)
    return sorted(set(gaps) | (expected - seen))


def write_inventory(stream):
    writer = csv.writer(stream)
    writer.writerow(["target", "case", "variant", "initial_status"])
    for item in inventory():
        writer.writerow([*item, "unrun"])


if __name__ == "__main__":
    import sys
    write_inventory(sys.stdout)
