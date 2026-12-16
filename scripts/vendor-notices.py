"""Install notices for the exact Cargo dependency sources in the release archive."""

import json
from pathlib import Path
import shutil
import sys
import tomllib

vendor, destination = map(Path, sys.argv[1:])
vendor = vendor.resolve()
destination.mkdir(parents=True, exist_ok=True)
lock = tomllib.loads(Path("Cargo.lock").read_text())["package"]
expected = {(p["name"], p["version"]): p["checksum"] for p in lock if "source" in p}
inventory = []
for manifest in sorted(vendor.glob("*/Cargo.toml")):
    package = tomllib.loads(manifest.read_text())["package"]
    key = package["name"], package["version"]
    checksum = json.loads((manifest.parent / ".cargo-checksum.json").read_text())["package"]
    if expected.pop(key) != checksum:
        raise SystemExit(f"source checksum mismatch for {key}")
    license_text = package.get("license") or package.get("license-file")
    if not license_text:
        raise SystemExit(f"missing declared license in {key}")
    inventory.append(f"{key[0]} {key[1]} | {license_text} | crates.io | {checksum}")
    directory = destination / manifest.parent.name
    for path in sorted(manifest.parent.rglob("*")):
        if path.is_file() and path.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "AUTHORS")):
            target = directory / path.relative_to(manifest.parent)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, target)
if expected:
    raise SystemExit("vendor tree does not cover Cargo.lock")
(destination / "README").write_text(
    "Grelot Rust dependency notices\n\n"
    "The matching Grelot source archive contains these exact crates in vendor/ "
    "with their original notices and corresponding source, including Symphonia "
    "and its MPL-2.0 components. The same crate versions are available from crates.io.\n\n"
    + "\n".join(inventory) + "\n"
)
