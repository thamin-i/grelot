#!/usr/bin/env python3
"""Check Grelot rehearsal JSONL records without accepting partial runs."""

import argparse
from collections import Counter
import json
from pathlib import Path
import sys

TARGETS = {"debian-13", "ubuntu-26.04"}
PARTS = ("mixed", "pressure", "recovery")
SCHEDULE = {"rehearsal": (3, 3600), "full-day": (95, 86400)}
COMMON = (
    "revision", "lock_sha256", "workload", "workload_sha256", "fixture_seed",
    "clients", "replacements_per_burst", "interval_seconds", "ordinary_body_bytes",
    "image_bytes", "wav_bytes", "audio", "display",
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify_identity(manifest, identity):
    """Bind the observed executable hashes to an independently inspected candidate."""
    for key in ("revision", "lock_sha256", "workload_sha256"):
        require(manifest[key] == identity[key], f"{key} differs from the frozen candidate")
    expected = identity["targets"][manifest["target"]]
    require(expected["architecture"] == "amd64", "wrong candidate architecture")
    require(manifest["daemon_sha256"] == expected["binary_sha256"]["grelot"],
            "daemon digest differs from the frozen package")
    require(manifest["control_sha256"] == expected["binary_sha256"]["grelotctl"],
            "CLI digest differs from the frozen package")


def verify(path, mode):
    events = [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
    return verify_events(events, mode)


def verify_events(events, mode):
    require(len(events) >= 2, "missing manifest and completion records")
    manifest, completion = events[0], events[-1]
    require(manifest["event"] == "manifest" and manifest["mode"] == mode, "wrong manifest or mode")
    require(manifest["target"] in TARGETS, "unsupported distribution")
    require(not any(event["event"] == "failure" for event in events), "failure record present")
    cycles, duration = SCHEDULE[mode]
    require(completion["event"] == "complete" and completion["mode"] == mode,
            "missing completion")
    require(completion["clean_shutdown"] and completion["cycles"] == cycles
            and completion["scheduled_seconds"] == duration and completion["elapsed_seconds"] >= duration,
            "wrong duration, cycle count or shutdown result")

    phase_names = ["warmup", *(f"{cycle}-{part}" for cycle in range(1, cycles + 1) for part in PARTS),
                   "final-recovery"]
    started = [event["name"] for event in events if event["event"] == "phase"]
    finished = [event for event in events if event["event"] == "phase_complete"]
    require(started == phase_names and [event["name"] for event in finished] == phase_names,
            "missing, repeated or out-of-order phases")
    recovered = [event for event in events if event["event"] == "recovered"]
    require([event["phase"] for event in recovered] == phase_names + ["final-recovery"],
            "missing or out-of-order recovered checkpoints")
    for event in recovered:
        require(all(event[key] == 0 for key in ("live_ids", "audio_streams", "waiting_count", "children")),
                "work left at an idle checkpoint")

    traffic_events = [event for event in events if event["event"] == "traffic"]
    require(len(traffic_events) == 1, "missing or duplicate traffic summary")
    traffic = {name: value for name, value in traffic_events[0].items() if name != "event"}
    counted = Counter(accepted=1, replacement=1, closed=1)  # Final independent delivery after the schedule.
    profiles = []
    for phase in finished:
        name, rounds, outcomes = phase["name"], phase["rounds"], phase["outcomes"]
        require(rounds > 0, "missing workload rounds")
        if name.endswith("-mixed"):
            multiplier = manifest["replacements_per_burst"]
            expected = dict(accepted=2, closed=2, replacement=multiplier, malformed_rejected=1)
        elif name.endswith("-pressure"):
            expected = dict(accepted=6, closed=6, replacement=manifest["replacements_per_burst"] + 1,
                            purge_failed_as_expected=1)
            profiles.extend((name, enabled) for _ in range(rounds) for enabled in (True, False))
        else:
            expected = dict(accepted=1, closed=1, replacement=1)
        require(outcomes == {key: value * rounds for key, value in expected.items()},
                f"unexpected outcomes in {name}")
        counted.update(outcomes)
    require(dict(counted) == traffic, "traffic summary does not match the observed phases")
    require([(record["phase"], record["persistent"]) for record in events if record["event"] == "profile"]
            == profiles, "missing storage profile transitions")

    decoder = [record["peak"] for record in events
               if record["event"] == "resource" and record["name"] == "decoder_children"]
    ceilings = [record["peak"] for record in events
                if record["event"] == "resource" and record["name"] == "observed_child_staging_ceiling_bytes"]
    bounds = [record for record in events if record["event"] == "bounds"]
    require(len(decoder) == len(ceilings) == len(phase_names) and 0 < max(decoder) <= 2,
            "missing decoder observations or excess children")
    require(len(bounds) == 1 and 0 < bounds[0]["decoder_vm_peak_kib"] <= 256 * 1024,
            "missing child address-space samples or excess address space")
    require(max(ceilings) <= 32 * 1024 * 1024, "staging estimate exceeded 32 MiB")
    return manifest, completion, traffic, recovered


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=SCHEDULE, default="rehearsal")
    parser.add_argument("--identity", type=Path, help="frozen candidate identity with per-target ELF digests")
    parser.add_argument("debian", type=Path)
    parser.add_argument("ubuntu", type=Path)
    args = parser.parse_args()
    if args.mode == "full-day" and args.identity is None:
        parser.error("--identity is required for full-day verification")
    try:
        results = [verify(path, args.mode) for path in (args.debian, args.ubuntu)]
        first, second = [record[0] for record in results]
        require([first["target"], second["target"]] == ["debian-13", "ubuntu-26.04"],
                "expected Debian and Ubuntu runs in that order")
        require(all(first[key] == second[key] for key in COMMON), "build or workload identities differ")
        if args.identity:
            identity = json.loads(args.identity.read_text())
            for manifest in (first, second):
                verify_identity(manifest, identity)
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"Invalid rehearsal evidence: {error}", file=sys.stderr)
        return 1
    for manifest, completion, traffic, recovered in results:
        print(json.dumps({"target": manifest["target"], "elapsed_seconds": completion["elapsed_seconds"],
                          "traffic": traffic, "idle_rss_kib": [point["VmRSS"] for point in recovered],
                          "idle_fds": [point["fds"] for point in recovered],
                          "daemon_sha256": manifest["daemon_sha256"],
                          "control_sha256": manifest["control_sha256"]}, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
