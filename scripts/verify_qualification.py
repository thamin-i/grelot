#!/usr/bin/env python3
"""Reconcile reviewed M13 attempts against a versioned candidate and inventory."""

import argparse
from collections import Counter
from datetime import datetime
from hashlib import sha256
import json
from pathlib import Path
import runpy


ROOT = Path(__file__).resolve().parents[1]
TARGETS = {"debian13": "debian-13", "ubuntu26.04": "ubuntu-26.04"}
CRITERIA = tuple(f"AC{number:02}" for number in range(1, 13))
STATES = {"passed", "unrun", "failed", "blocked"}
BACKENDS = ("pulseaudio", "pipewire")
RELEASE_REHEARSAL_SECONDS = 3600
CAPACITY_OFFSETS = [0, 900, 1800, 2700, 3525]


def records(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def selected_attempts(attempts, identity):
    current = {}
    seen = set()
    for row in attempts:
        key = row["target"], row["case"], row["variant"]
        attempt = row["attempt"]
        if not attempt or attempt in seen or row["status"] not in STATES:
            raise ValueError(f"invalid or duplicate attempt for {key}")
        if row.get("supersedes") != current.get(key, {}).get("attempt"):
            raise ValueError(f"missing or incorrect preceding attempt for {key}")
        if row.get("supersedes") and not row.get("retest_reason"):
            raise ValueError(f"missing retest reason for {key}")
        seen.add(attempt)
        expected = identity["targets"][TARGETS[key[0]]]["package_sha256"]
        if row.get("package_sha256") != expected or row.get("revision") != identity["revision"]:
            row = row | {"status": "blocked"}
        current[key] = row
    return current


def audio_gaps(selected, identity, evidence, registry, gaps):
    """Require one complete installed run per target, bound to the reviewed artifacts."""
    blocked = set()
    for target, distribution in TARGETS.items():
        keys = {(target, case, "installed/" + name) for case, name in registry["installed_audio"]()}
        if keys.intersection(gaps):
            # Reconciliation already flagged missing, skipped or untrusted paths.
            blocked.update(keys)
            continue
        paths = {selected[key]["evidence"] for key in keys}
        if len(paths) != 1:
            blocked.update(keys)
            continue
        installed = identity["targets"][distribution]
        try:
            report = json.loads((evidence / paths.pop()).read_text())
            events = report.pop("events")
            if type(report["exit"]) is not int or report != {
                "exit": 0,
                "target": target,
                "binary_sha256": installed["binary_sha256"],
                "package_sha256": installed["package_sha256"],
                "archive_sha256": identity["archive_sha256"],
                "fixture_sha256": sha256((ROOT / "tests/test_urgency_sounds.py").read_bytes()).hexdigest(),
            } or sorted(events) != sorted(registry["audio_probes"]()):
                blocked.update(keys)
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            blocked.update(keys)
    return blocked


def installed_events(evidence, label, identity, target, minimum_seconds):
    installed = identity["targets"][target]
    expected = {
        f"packages/{name}_{identity['package_version']}_amd64.deb": digest
        for name, digest in installed["package_sha256"].items()
    }
    expected[f"grelot-{identity['version']}.tar.gz"] = identity["archive_sha256"]
    binding = (evidence / "bindings" / f"{label}.sha256").read_text().splitlines()
    pairs = [row.split(maxsplit=1) for row in binding]
    log = (evidence / "rehearsals" / f"{label}.serial.log").read_text(errors="replace").splitlines()
    if not (len(pairs) == len(expected) and {name: digest for digest, name in pairs} == expected
            and all(f"{name}: OK" in log for name in expected)
            and all(f"{digest}  /usr/bin/{name}" in log for name, digest in installed["binary_sha256"].items())
            and [line for line in log if line.startswith("GRELOT-M13 GUEST EXIT ")] == ["GRELOT-M13 GUEST EXIT 0"]):
        raise ValueError(f"missing or inconsistent installed evidence for {label}")
    starts = [line.removeprefix("GRELOT-M13 START ") for line in log if line.startswith("GRELOT-M13 START ")]
    ends = [line.removeprefix("GRELOT-M13 END ") for line in log if line.startswith("GRELOT-M13 END ")]
    if len(starts) != 1 or len(ends) != 1 or not starts[0].endswith("Z") or not ends[0].endswith("Z"):
        raise ValueError(f"missing or ambiguous guest clock evidence for {label}")
    wall_elapsed = (datetime.fromisoformat(ends[0]) - datetime.fromisoformat(starts[0])).total_seconds()
    if wall_elapsed < minimum_seconds:
        raise ValueError(f"guest clock duration was less than scheduled for {label}")
    return [json.loads(line) for line in log if line.startswith('{"') and line.endswith("}")]


def verify_capacity_fixture(events):
    fixtures = [event for event in events if event["event"] == "capacity-fixture"]
    expected = sha256((ROOT / "tests/test_resilience.py").read_bytes()).hexdigest()
    if fixtures != [{"event": "capacity-fixture", "sha256": expected}]:
        raise ValueError("missing or inconsistent capacity fixture identity")


def verify_release_rehearsals(evidence, identity, summary):
    tools = runpy.run_path(str(ROOT / "scripts/verify_rehearsal.py"))
    failures = []
    for target in TARGETS.values():
        short = target.split("-")[0]
        for backend in BACKENDS:
            label = f"{short}-{backend}-rehearsal"
            try:
                events = installed_events(evidence, label, identity, target, RELEASE_REHEARSAL_SECONDS)
                manifest, completion, _, _ = tools["verify_events"](events, "rehearsal")
                tools["verify_identity"](manifest, identity)
                reported = summary["rehearsals"][f"{target}-{backend}"]
                if (manifest["target"] != target or manifest["audio"] != backend
                        or completion["elapsed_seconds"] != reported["elapsed_seconds"]):
                    raise ValueError("completion does not match the rehearsal summary")
            except (OSError, KeyError, TypeError, ValueError) as error:
                failures.append(f"{label}: {type(error).__name__}")

        label = f"{short}-pipewire-release-capacity"
        try:
            events = installed_events(evidence, label, identity, target, CAPACITY_OFFSETS[-1])
            verify_capacity_fixture(events)
            checkpoints = [event for event in events if event["event"] == "capacity-checkpoint"]
            if not (checkpoints == summary["capacity"][target]["checkpoints"]
                    and [row["scheduled_seconds"] for row in checkpoints] == CAPACITY_OFFSETS
                    and all(row["elapsed_seconds"] >= row["scheduled_seconds"] and row["test_exit"] == 0
                            for row in checkpoints)):
                raise ValueError("missing or unsuccessful capacity checkpoint")
        except (OSError, KeyError, TypeError, ValueError) as error:
            failures.append(f"{label}: {type(error).__name__}")
    return failures


def qualification(identity_file, attempts, criteria, rehearsal, evidence):
    identity_bytes = identity_file.read_bytes()
    identity = json.loads(identity_bytes)
    if set(identity["targets"]) != set(TARGETS.values()):
        raise ValueError("candidate target matrix differs")
    if any(entry["architecture"] != "amd64" for entry in identity["targets"].values()):
        raise ValueError("unexpected candidate architecture")
    artifact = sha256(identity_bytes).hexdigest()
    fixture = runpy.run_path(str(ROOT / "tests/registry.py"))
    required = fixture["inventory"]()
    selected = selected_attempts(attempts, identity)
    gaps = fixture["reconcile"](required, selected.values(), artifact, evidence)
    gaps = sorted(set(gaps) | audio_gaps(selected, identity, evidence, fixture, gaps))
    counts = Counter(
        "blocked" if status == "passed" else status
        for status in (selected.get(row, {}).get("status", "unrun") for row in gaps)
    )

    required_criteria = {(target, criterion) for target in TARGETS for criterion in CRITERIA}
    actual_criteria = {}
    for row in criteria:
        key = row["target"], row["criterion"]
        if key not in required_criteria or key in actual_criteria or row["status"] not in STATES:
            raise ValueError(f"unknown or duplicate criterion {key}")
        status = row["status"]
        if status == "passed":
            path = (evidence / row.get("evidence", "")).resolve()
            if not (row.get("digest") == artifact and row.get("reviewed_by") and row.get("observation")
                    and not row.get("skipped") and path.is_relative_to(evidence.resolve())
                    and path.is_file() and path.stat().st_size
                    and sha256(path.read_bytes()).hexdigest() == row.get("sha256")):
                status = "blocked"
        actual_criteria[key] = status
    blocked = sorted(key for key in required_criteria if actual_criteria.get(key) != "passed")

    rehearsals_passed = (
        rehearsal.get("archive_sha256") == identity["archive_sha256"]
        and rehearsal.get("minimum_seconds") == RELEASE_REHEARSAL_SECONDS
        and rehearsal.get("ac11_rehearsals_and_pressure_passed") is True
        and set(rehearsal.get("rehearsals", {})) == {
            f"{target}-{audio}" for target in TARGETS.values() for audio in BACKENDS
        }
        and set(rehearsal.get("capacity", {})) == set(TARGETS.values())
        and all(row.get("status") == "passed"
                and row.get("elapsed_seconds", 0) >= RELEASE_REHEARSAL_SECONDS
                for row in rehearsal["rehearsals"].values())
        and all(row.get("status") == "passed" for row in rehearsal["capacity"].values())
    )
    rehearsal_gaps = verify_release_rehearsals(evidence, identity, rehearsal) if rehearsals_passed else []
    rehearsals_passed = rehearsals_passed and not rehearsal_gaps
    return {
        "verdict": "blocked" if gaps or blocked or not rehearsals_passed else "ready",
        "candidate_sha256": artifact,
        "candidate_revision": identity["revision"],
        "required_variant_count": len(required),
        "accepted_variant_count": len(required) - len(gaps),
        "variant_gaps_by_status": dict(counts),
        "variant_gaps": gaps,
        "criterion_gaps": blocked,
        "rehearsal_evidence_gaps": rehearsal_gaps,
        "rehearsals_passed": rehearsals_passed,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("identity", type=Path)
    parser.add_argument("attempts", type=Path)
    parser.add_argument("criteria", type=Path)
    parser.add_argument("rehearsals", type=Path)
    parser.add_argument("evidence", type=Path)
    args = parser.parse_args()
    try:
        result = qualification(args.identity, records(args.attempts), records(args.criteria),
                               json.loads(args.rehearsals.read_text()), args.evidence)
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(2, f"Invalid qualification evidence: {error}\n")
    print(json.dumps(result, indent=2, sort_keys=True))
    return int(result["verdict"] != "ready")


if __name__ == "__main__":
    raise SystemExit(main())
