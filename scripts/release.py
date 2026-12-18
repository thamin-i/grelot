"""Version checks, release assets and draft creation for Grelot."""

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tomllib

REPO = "thamin-i/grelot"
TARGETS = {"debian": "debian-13-amd64", "ubuntu": "ubuntu-26.04-amd64"}
PACKAGES = ("grelot", "grelotctl")
NUMBER = r"(?:0|[1-9][0-9]*)"
UPSTREAM = rf"{NUMBER}\.{NUMBER}\.{NUMBER}(?:-rc\.[1-9][0-9]*)?"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def api(path):
    return json.loads(output("gh", "api", f"repos/{REPO}/{path}"))


@dataclass(frozen=True)
class Version:
    upstream: str
    debian: str

    @classmethod
    def parse(cls, value):
        base, _, revision = value.rpartition("-")
        upstream = base.replace("~rc.", "-rc.")
        require(re.fullmatch(UPSTREAM, upstream) and re.fullmatch(r"[1-9][0-9]*", revision)
                and base == upstream.replace("-rc.", "~rc."), f"Invalid Debian version {value}")
        return cls(upstream, value)

    @property
    def tag(self):
        return "v" + self.upstream

    @property
    def archive(self):
        return f"grelot-{self.upstream}.tar.gz"

    @property
    def prerelease(self):
        return "-rc." in self.upstream

    def native(self, package):
        return f"{package}_{self.debian}_amd64.deb"

    def download(self, package, target):
        return f"{package}_{self.debian.replace('~', '-')}_{target}.deb"


def versions():
    changelog = Path("debian/changelog").read_text()
    entries = re.findall(r"^grelot \(([^)]+)\) ", changelog, re.M)
    return [Version.parse(entry) for entry in entries[:2]]


def current():
    version = versions()[0]
    cargo = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
    require(cargo == version.upstream, "Cargo.toml and debian/changelog disagree")
    locked = tomllib.loads(Path("Cargo.lock").read_text())["package"]
    workspace = {p["name"]: p["version"] for p in locked if "source" not in p}
    require(set(PACKAGES) <= workspace.keys() and set(workspace.values()) == {cargo},
            "Cargo.lock workspace versions disagree")
    return version


def validate_run(version, event, ref, sha):
    require(output("git", "rev-parse", "HEAD") == sha, "Checkout differs from event")
    if event == "pull_request":
        return  # Unprivileged test build only. No signing or draft job runs.
    if event == "push":
        require(ref == "refs/tags/" + version.tag, "Tag does not match the candidate version")
        require(output("git", "rev-parse", ref + "^{commit}") == sha, "Unexpected tag target")
    else:
        require(event == "workflow_dispatch" and ref == "refs/heads/main",
                "Rehearsals can only run on main")
    require(os.environ["GITHUB_REF_PROTECTED"] == "true", "Release ref is not protected")
    subprocess.run(["git", "merge-base", "--is-ancestor", sha, "origin/main"], check=True)
    runs = api(f"actions/workflows/ci.yml/runs?event=push&branch=main&head_sha={sha}")["workflow_runs"]
    require(runs and runs[0]["head_sha"] == sha and runs[0]["head_branch"] == "main"
            and runs[0]["event"] == "push" and runs[0]["conclusion"] == "success",
            "The exact main commit must pass Grelot CI before release or rehearsal")
    print("Validated main CI:", runs[0]["html_url"])


def previous(target, dest):
    """Use the preceding real release pair, never a relabeled candidate."""
    version, prior = versions()
    require(version.tag != prior.tag, "Previous release must have a distinct tag")
    release = api(f"releases/tags/{prior.tag}")
    require(release["tag_name"] == prior.tag and not release["draft"], "Invalid prior release")
    hashes = {a["name"]: a["digest"] for a in release["assets"]}
    dest.mkdir()
    for package in PACKAGES:
        public = prior.download(package, target)
        path = dest / prior.native(package)
        subprocess.run(["gh", "release", "download", prior.tag, "--repo", REPO,
                        "--pattern", public, "--output", path], check=True)
        require("sha256:" + digest(path) == hashes[public], "Previous package digest mismatch")
        print(prior.tag, public, hashes[public])


def manifests(version, assets):
    internal, downloads = {}, {}
    archive = version.archive
    internal[archive] = downloads[archive] = digest(assets / archive)
    for target in TARGETS.values():
        for package in PACKAGES:
            public = version.download(package, target)
            value = digest(assets / public)
            downloads[public] = internal[f"{target}/{version.native(package)}"] = value
    expected = set(downloads) | {"SHA256SUMS", "SHA256SUMS.downloads"}
    require(all(p.is_file() and not p.is_symlink() and p.stat().st_size for p in assets.iterdir()),
            "Unexpected or empty release asset")
    require({p.name for p in assets.iterdir()} <= expected, "Unexpected release filename")
    return {name: "".join(f"{items[key]}  {key}\n" for key in sorted(items))
            for name, items in (("SHA256SUMS", internal), ("SHA256SUMS.downloads", downloads))}


def assemble(version, root, dest, source_sha):
    assets = dest / "assets"
    assets.mkdir(parents=True)
    archive = root / "source" / version.archive
    require(digest(archive) == source_sha, "Source archive changed")
    shutil.copyfile(archive, assets / archive.name)
    for target in TARGETS.values():
        directory = root / target
        expected = {version.native(package) for package in PACKAGES}
        require({p.name for p in directory.iterdir()} == expected | {"qualified.sha256"},
                f"Unexpected candidate inventory for {target}")
        for package in PACKAGES:
            src = directory / version.native(package)
            shutil.copyfile(src, assets / version.download(package, target))
        checks = "".join(f"{digest(directory / name)}  {name}\n" for name in sorted(expected))
        require((directory / "qualified.sha256").read_text() == checks, "Qualified package changed")
    for name, contents in manifests(version, assets).items():
        (assets / name).write_text(contents)
    changes = Path("debian/changelog").read_text().split("\n -- ", 1)[0].split("\n", 1)[1]
    description = "Pre-release" if version.prerelease else "Stable release"
    notes = f"""{description} for i3 on X11 · Debian 13 and Ubuntu 26.04 LTS (amd64)

{changes.strip()}

Download the matching grelot and grelotctl packages for your distribution.
Verify the downloaded files with SHA256SUMS.downloads. SHA256SUMS records the original build paths.
The attached {version.archive} includes the sources needed for an offline Cargo build.

[Installation guide](https://github.com/{REPO}/wiki/Install-the-packages) · [Verification](https://github.com/{REPO}/blob/{version.tag}/support/releases.md)
"""
    (dest / "notes.md").write_text(notes)


def verify(version, assets):
    for name, contents in manifests(version, assets).items():
        require((assets / name).read_bytes() == contents.encode(), f"Mismatch in {name}")
    return {p.name: "sha256:" + digest(p) for p in assets.iterdir()}


def compare(version, first, second):
    """Compare two complete release sets without rewriting either manifest."""
    names = verify(version, first)
    verify(version, second)
    differences = []
    for name in sorted(names):
        left, right = first / name, second / name
        require(not left.samefile(right), f"Both builds reference the same file: {name}")
        if left.read_bytes() != right.read_bytes():
            differences.append(name)
    require(not differences, "Release assets differ: " + ", ".join(differences))


def draft(version, dest):
    # A tag push is the only route to a draft. Publication belongs to a human.
    require(os.environ["GITHUB_EVENT_NAME"] == "push"
            and os.environ["GITHUB_REF"] == "refs/tags/" + version.tag,
            "Refusing draft outside a matching tag push")
    assets = dest / "assets"
    hashes = verify(version, assets)
    tags = output("gh", "api", "--paginate", f"repos/{REPO}/releases?per_page=100",
                  "--jq", ".[].tag_name").splitlines()
    require(version.tag not in tags, "A release or draft already exists for this tag")
    args = ["gh", "release", "create", version.tag, "--repo", REPO, "--draft", "--verify-tag",
            "--title", f"Grelot {version.upstream}", "--notes-file", dest / "notes.md"]
    if version.prerelease:
        args.extend(["--prerelease", "--latest=false"])
    subprocess.run([*args, *sorted(assets.iterdir())], check=True)
    info = json.loads(output("gh", "release", "view", version.tag, "--repo", REPO,
                             "--json", "databaseId,isDraft,isPrerelease,tagName"))
    require(info["isDraft"] and info["tagName"] == version.tag
            and info["isPrerelease"] == version.prerelease, "Unexpected GitHub draft state")
    uploaded = api(f"releases/{info['databaseId']}/assets")
    require(len(uploaded) == len(hashes) and {a["name"]: a["digest"] for a in uploaded} == hashes,
            "Draft upload differs from the verified assets. Do not publish.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("version")
    commands.add_parser("gate")
    prev = commands.add_parser("previous")
    prev.add_argument("target", choices=TARGETS.values())
    prev.add_argument("dest", type=Path)
    build = commands.add_parser("assemble")
    build.add_argument("root", type=Path)
    build.add_argument("dest", type=Path)
    build.add_argument("source_sha")
    comparison = commands.add_parser("compare")
    comparison.add_argument("first", type=Path)
    comparison.add_argument("second", type=Path)
    for command in ["verify", "draft"]:
        commands.add_parser(command).add_argument("dest", type=Path)
    args = parser.parse_args()
    version = current()
    if args.action == "version":
        print(version.upstream, version.debian)
    elif args.action == "gate":
        validate_run(version, os.environ["GITHUB_EVENT_NAME"], os.environ["GITHUB_REF"],
                     os.environ["GITHUB_SHA"])
        print(version.tag)
    elif args.action == "previous":
        previous(args.target, args.dest)
    elif args.action == "assemble":
        assemble(version, args.root, args.dest, args.source_sha)
    elif args.action == "verify":
        verify(version, args.dest / "assets")
    elif args.action == "compare":
        compare(version, args.first / "assets", args.second / "assets")
        print("All seven release assets are byte-identical")
    elif args.action == "draft":
        draft(version, args.dest)


if __name__ == "__main__":
    main()
