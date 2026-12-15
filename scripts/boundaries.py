"""M01 F01. Check every declared internal edge and the effective Linux graphs."""
import json
import subprocess
import tomllib
from pathlib import Path

RULES = {
    "grelot-core": set(),
    "grelot-protocol": set(),
    "grelot-config": set(),
    "grelot": {"grelot-config", "grelot-protocol", "grelot-core"},
    "grelotctl": {"grelot-config", "grelot-protocol"},
}
DAEMON = {"grelot-core", "grelot", "x11rb", "gtk4", "libpulse-binding",
          "rusqlite", "resvg", "symphonia", "image", "cairo-rs", "pango",
          "url", "roxmltree", "gtk4-sys", "libpulse-sys", "libsqlite3-sys"}


def require(condition, reason):
    if not condition:
        raise SystemExit(reason)


def validate(metadata):
    members = set(metadata["workspace_members"])
    by_id = {p["id"]: p for p in metadata["packages"]}
    require(len(members) == 5 and {by_id[k]["name"] for k in members} == set(RULES),
            "workspace membership changed")
    for key in members:
        p = by_id[key]
        name = p["name"]
        require(p["edition"] == "2024" and p["rust_version"] == "1.85.1", name)
        require(Path(p["manifest_path"]).parent.name == name, "package path")
        edges = {d["name"] for d in p["dependencies"]}
        require(edges.intersection(RULES) == RULES[name], f"forbidden internal edge on {name}")
        if name == "grelot-core":
            require(not edges, "review any new engine dependency before admission")
        elif name != "grelot":
            require(not (edges & DAEMON), f"daemon dependency on {name}")
        manifest = tomllib.loads(Path(p["manifest_path"]).read_text())
        for group in ("dependencies", "dev-dependencies", "build-dependencies"):
            require(all(isinstance(spec, dict) and spec.get("workspace")
                        for spec in manifest.get(group, {}).values()), f"uncentralized dependency on {name}")
    for node in metadata["resolve"]["nodes"]:
        if by_id[node["id"]]["name"] == "libsqlite3-sys":
            require(not any(f.startswith("bundled") for f in node["features"]), "bundled SQLite")
    for binary in ("grelotctl", "grelot"):
        tree = subprocess.check_output(["cargo", "tree", "--locked", "-p", binary,
                                        "--edges", "normal,build", "--prefix", "none",
                                        "--format", "{p}"], text=True)
        graph = {line.split()[0] for line in tree.splitlines()}
        require("gio" in graph, "missing GIO")
        if binary == "grelotctl":
            require(not graph & DAEMON, "transitive daemon dependency in CLI")
        print(f"{binary} normal/build graph: {len(graph)} distinct names")


if __name__ == "__main__":
    root = tomllib.loads(Path("Cargo.toml").read_text())
    require(root["workspace"]["resolver"] == "3", "wrong resolver")
    host = next(line.split()[1] for line in subprocess.check_output(
        ["rustc", "-vV"], text=True).splitlines() if line.startswith("host:"))
    data = subprocess.check_output(["cargo", "metadata", "--locked", "--format-version", "1",
                                    "--filter-platform", host])
    validate(json.loads(data))
    print("F01 workspace, toolchain declarations, dependency boundaries and system SQLite verified")

