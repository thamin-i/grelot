"""Report CI outcomes without copying test output, XML or fixture data to GitHub."""
from pathlib import Path
import re
import sys

platform, result, path = sys.argv[1:]
label = {"debian": "Debian 13", "ubuntu": "Ubuntu 26.04 LTS"}[platform]
print(f"### {label} · {result}\n")
if result == "skipped":
    print("Validation did not start. Check the image build and dependency fetch.")
    sys.exit()

log = Path(path).read_text(errors="replace")
version = re.search(r"^release: (\d+\.\d+\.\d+)$", log, re.M)
if version:
    print(f"- Rust {version[1]}")
verified = re.search(r"^Verified all (\d+) independent probe and harness results$", log, re.M)
if verified:
    print(f"- {verified[1]} registered probes passed")

if result != "success":
    stages = re.findall(r"^Checking (formatting|dependency boundaries|locked builds|Rust tests|"
                        r"Clippy|desktop probes|probe inventory|inventories)$", log, re.M)
    if platform == "debian" and version and version[1] != "1.85.1":
        print("- Debian must use Rust 1.85.1")
    if stages:
        print(f"- Last check started: {stages[-1]}")
    # Restrict identifiers to the registered test names, excluding parameter values.
    known = {line.split("[")[0] for line in Path("tests/probes.txt").read_text().splitlines()}
    failed = re.findall(r"^(?:FAILED|ERROR) tests/\w+\.py::(test_\w+)", log, re.M)
    for name in sorted(known.intersection(failed)):
        print(f"- Failed probe: `{name}`")
    print(f"- Reproduce in a prepared checkout with `scripts/linux {platform}`.")
