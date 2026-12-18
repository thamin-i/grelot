from collections import Counter
import hashlib
import io

import pytest

from registry import CASES, inventory, obligations, reconcile, scenarios, settings, write_inventory


def test_inventory():
    rows = list(scenarios())
    counts = Counter(case for case, _ in rows)
    frozen = set(CASES["cases"])
    assert len(frozen) == 80 and set(counts) == frozen
    assert counts["N04a"] == 120
    assert len(set(settings())) == 110
    for prefix, total in [("hint/", 32), ("category/", 24), ("capability/", 18), ("method/", 16)]:
        assert sum(v.startswith(prefix) for _, v in rows) == total
    checks = Counter(k for k, _ in obligations())
    assert checks["section7"] == 22 and checks["follow-up"] == 10
    assert sum(k.startswith("T") for k in checks) == 26
    assert all(checks[c] == 6 for c in ("C01", "C02", "C03"))
    audio = [(case, variant) for case, variant in obligations() if case.startswith("S")]
    assert len(audio) == 24 and {case for case, _ in audio} == {f"S{i:02}" for i in range(1, 13)}
    assert len(inventory()) == len(set(inventory())) == 2 * (len(rows) + len(list(obligations())))
    # Keep case and variant drift visible even when the totals stay the same.
    output = io.StringIO(newline="")
    write_inventory(output)
    assert hashlib.sha256(output.getvalue().encode()).hexdigest() == (
        "59490c34cfc21d38e9e6fc973569cda8e5484805f38454e1e40fbaa99f89e280"
    )


@pytest.mark.parametrize("fault", [
    "none", "omitted", "missing-evidence", "unavailable", "skipped",
    "hidden-skip", "blocked", "failed", "unrun", "stale", "tampered", "duplicate",
])
def test_evidence(tmp_path, fault):
    artifact = "1" * 64
    report = tmp_path / "synthetic.txt"
    report.write_text("test harness self-check")
    row = dict(target="test", case="fake", variant="one", status="passed",
               fixture="dummy", client="test", toolchain="test", revision="test",
               expected="ok", observed="ok", digest=artifact, fixture_ready=True,
               evidence=report.name, sha256=hashlib.sha256(report.read_bytes()).hexdigest())
    required = [("test", "fake", "one")]
    if fault == "duplicate":
        with pytest.raises(ValueError):
            reconcile(required, [row, row], artifact, tmp_path)
        return
    if fault in ("skipped", "blocked", "failed", "unrun"):
        row["status"] = fault
    elif fault == "missing-evidence":
        row["evidence"] = "missing"
    elif fault == "unavailable":
        row["fixture_ready"] = False
    elif fault == "hidden-skip":
        row["skipped"] = True
    elif fault == "stale":
        row["digest"] = "2" * 64
    elif fault == "tampered":
        report.write_text("changed")
    attempts = [] if fault == "omitted" else [row]
    gaps = reconcile(required, attempts, artifact, tmp_path)
    assert gaps == ([] if fault == "none" else required)


def test_installed_audio_evidence(tmp_path):
    """A signed-off variant cannot stand in for a failed or skipped installed run."""
    import json
    from pathlib import Path
    import runpy

    root = Path(__file__).resolve().parents[1]
    gate = runpy.run_path(str(root / "scripts/verify_qualification.py"))
    registry = runpy.run_path(str(root / "tests/registry.py"))
    identity = {"archive_sha256": "a" * 64, "targets": {}}
    selected = {}
    reports = {}
    for target, distribution in gate["TARGETS"].items():
        installed = {key: {"grelot": target + key, "grelotctl": target + key + "-cli"}
                     for key in ("binary_sha256", "package_sha256")}
        identity["targets"][distribution] = installed
        reports[target] = dict(installed, target=target, archive_sha256=identity["archive_sha256"],
                               fixture_sha256=hashlib.sha256((root / "tests/test_urgency_sounds.py").read_bytes()).hexdigest(),
                               exit=0, events=list(registry["audio_probes"]()))
        (tmp_path / target).write_text(json.dumps(reports[target]))
        for case, name in registry["installed_audio"]():
            selected[target, case, "installed/" + name] = {"evidence": target}

    def blocked(gaps=()):
        return gate["audio_gaps"](selected, identity, tmp_path, registry, gaps)

    assert not blocked()
    keys = {key for key in selected if key[0] == "debian13"}
    first = next(iter(keys))
    assert blocked([first]) == keys
    selected[first]["evidence"] = "elsewhere"
    assert blocked() == keys
    selected[first]["evidence"] = "debian13"
    good = reports["debian13"]
    events = good["events"]
    name, phase, _ = events[1]
    for change in (
        {"events": events[1:]}, {"events": events + [events[0]]},
        {"events": [events[0], [name, phase, "skipped"], *events[2:]]},
        {"events": [*events[:-1], [name, "teardown", "failed"]]},
        {"binary_sha256": reports["ubuntu26.04"]["binary_sha256"]},
        {"package_sha256": {}}, {"archive_sha256": "b" * 64}, {"fixture_sha256": "stale"},
        {"target": "ubuntu26.04"}, {"exit": 1}, {"skipped": True},
    ):
        (tmp_path / "debian13").write_text(json.dumps(good | change))
        assert blocked() == keys, change
