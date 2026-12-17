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
    for name in sorted(set(re.findall(r"^test ([\w:]+) \.\.\. FAILED$", log, re.M))):
        print(f"- Failed Rust test: `{name}`")
    for code in sorted(set(re.findall(r"^error\[(E\d{4})\]", log, re.M))):
        print(f"- Compiler error: `{code}`")
    # Keep only source-relative positions, never the associated panic or diagnostic text.
    locations = re.findall(r"(?:panicked at |--> |Diff in )(?:/src/)?"
                           r"(crates/[\w/-]+\.rs:\d+(?::\d+)?)", log)
    for location in dict.fromkeys(locations):
        print(f"- Rust location: `{location}`")
    # Identify the registered variant without publishing any parameter values.
    probes = Path("tests/probes.txt").read_text().splitlines()
    known = {line.split("[")[0] for line in probes}
    failed = re.findall(r"^(?:FAILED|ERROR) tests/\w+\.py::(test_\w+)(\[[^\n]*?\])?(?= - |$)", log, re.M)
    for name, params in sorted(set(failed)):
        if name in known:
            case = name + params
            where = f" (tests/probes.txt line {probes.index(case) + 1})" if case in probes else ""
            print(f"- Failed probe: `{name}`{where}")
    frames = re.findall(r"^(tests/\w+\.py:\d+): in ", log, re.M)
    for frame in dict.fromkeys(frames):
        print(f"- Test location: `{frame}`")
    print(f"- Reproduce in a prepared checkout with `scripts/linux {platform}`.")
