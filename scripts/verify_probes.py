"""Fail closed on an incomplete or skipped M01 pytest run."""
import sys
import xml.etree.ElementTree as ET
from collections import Counter
from pathlib import Path

cases = ET.parse(sys.argv[1]).findall(".//testcase")
expected = Counter(Path("tests/probes.txt").read_text().splitlines())
actual = Counter(row.attrib["name"] for row in cases)
if not expected or actual != expected or any(len(row) for row in cases):
    raise SystemExit(f"Unexpected or incomplete evidence. Missing {expected-actual}, extra {actual-expected}")
print(f"Verified all {len(cases)} independent probe and harness results")

