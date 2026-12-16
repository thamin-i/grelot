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
    assert len(set(settings())) == 106
    for prefix, total in [("hint/", 32), ("category/", 24), ("capability/", 18), ("method/", 16)]:
        assert sum(v.startswith(prefix) for _, v in rows) == total
    checks = Counter(k for k, _ in obligations())
    assert checks["section7"] == 22 and checks["follow-up"] == 10
    assert sum(k.startswith("T") for k in checks) == 26
    assert all(checks[c] == 6 for c in ("C01", "C02", "C03"))
    assert len(inventory()) == len(set(inventory())) == 2 * (len(rows) + len(list(obligations())))
    # Keep case and variant drift visible even when the totals stay the same.
    output = io.StringIO(newline="")
    write_inventory(output)
    assert hashlib.sha256(output.getvalue().encode()).hexdigest() == (
        "37310a536acefff48913b616fb4fc612a289a17b750c97deb468a0f224af527e"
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

