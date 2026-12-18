"""Run with scripts/session --installed-audio in a disposable installed fixture.

Run alongside packages/, the matching source archive and tests/. Preserve
CARGO_TARGET_DIR/installed-audio.json and the full log for each attempt.
"""
from hashlib import file_digest
import json
import os
from pathlib import Path
import platform
import subprocess
import sys

import pytest

from registry import audio_probes


def digest(path):
    with path.open("rb") as source:
        return file_digest(source, "sha256").hexdigest()


class Results:
    def __init__(self):
        self.events = []

    def pytest_runtest_logreport(self, report):
        self.events.append([report.nodeid.split("::")[-1], report.when, report.outcome])


def main():
    if os.geteuid() == 0 or os.getenv("GRELOT_M01_ISOLATED") != "1":
        sys.exit("Use an unprivileged user in a disposable installed session")
    destination = Path(os.environ["CARGO_TARGET_DIR"]) / "installed-audio.json"
    if destination.exists():
        sys.exit("Use a fresh output directory for each attempt")

    # Bind the release namespace and executables before importing any clients.
    import test_delivery as wire
    wire.BIN = Path("/usr/bin")
    wire.CONTROL = "io.github.thamin_i.Grelot.Control1"
    wire.CONTROL_PATH = "/io/github/thamin_i/Grelot/Control1"
    release = platform.freedesktop_os_release()
    version = subprocess.check_output([wire.BIN / "grelot", "--version"], text=True).strip().split()[1]
    binaries = {}
    packages = {}
    for name in ("grelot", "grelotctl"):
        package = subprocess.check_output(
            ["dpkg-query", "-W", "-f=${Version}_${Architecture}", name], text=True
        )
        binaries[name] = digest(wire.BIN / name)
        packages[name] = digest(Path("packages") / f"{name}_{package}.deb")

    results = Results()
    report = {
        "target": release["ID"] + release["VERSION_ID"],
        "archive_sha256": digest(Path(f"grelot-{version}.tar.gz")),
        "binary_sha256": binaries,
        "package_sha256": packages,
        "fixture_sha256": digest(Path(__file__).with_name("test_urgency_sounds.py")),
        "events": results.events,
    }
    status = pytest.main(["-p", "no:cacheprovider", "-v", "-s", "--tb=short",
                          "tests/test_urgency_sounds.py"], plugins=[results])
    report["exit"] = int(status)
    with destination.open("x") as output:
        json.dump(report, output, sort_keys=True)
    if status or sorted(results.events) != sorted(audio_probes()):
        sys.exit("Installed audio matrix failed or changed")


if __name__ == "__main__":
    main()
