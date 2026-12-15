"""Write a path-free review inventory using only Cargo metadata and its lock."""
import csv
import json
from pathlib import Path
import subprocess
import sys
import tomllib

target = next(line.split()[1] for line in subprocess.check_output(
    ["rustc", "-vV"], text=True).splitlines() if line.startswith("host:"))
data = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target]))
packages = {p["id"]: p for p in data["packages"]}
nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
members = set(data["workspace_members"])
direct = {d for key in members for d in nodes[key]["dependencies"]} - members
locked = tomllib.loads(Path("Cargo.lock").read_text())["package"]
checksums = {(p["name"], p["version"]): p["checksum"] for p in locked if "checksum" in p}


def transitive(pkg_id):
    seen = set()
    todo = list(nodes[pkg_id]["dependencies"])
    while todo:
        key = todo.pop()
        if key not in seen:
            seen.add(key)
            todo.extend(nodes[key]["dependencies"])
    return seen


out = csv.writer(sys.stdout, lineterminator="\n")
out.writerow(["name", "version", "relationship", "license", "rust_version",
              "resolved_features", "reachable_dependencies", "source_sha256"])
for key in sorted(nodes.keys() - members):
    p = packages[key]
    out.writerow([p["name"], p["version"], "direct" if key in direct else "transitive",
                  p["license"] or "review license file", p["rust_version"] or "unspecified",
                  " ".join(sorted(nodes[key]["features"])), len(transitive(key)),
                  checksums[p["name"], p["version"]]])

