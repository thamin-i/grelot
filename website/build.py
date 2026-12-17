"""Assemble the public site from a reviewed file list and published Grelot releases."""

import argparse
import hashlib
import html
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import wave
from array import array

HERE = Path(__file__).resolve().parent
PROJECT = HERE.parent
REPO = "thamin-i/grelot"
DISTRIBUTIONS = {"debian-13": "Debian 13", "ubuntu-26.04": "Ubuntu 26.04 LTS"}
CHIMES = {"droplet": "low", "halo": "normal", "meteor": "critical"}
SOUNDS = PROJECT / "support/themes/nightfall/sounds"
TAG = re.compile(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-rc\.([1-9]\d*))?", re.ASCII)


def select_releases(releases):
    """Offer the newest stable and any newer candidate. Never mix their files."""
    channels = {}
    for item in releases:
        match = TAG.fullmatch(item["tag_name"])
        if item["draft"] or not match:
            continue
        rc = match[4] is not None
        if rc != item["prerelease"]:
            raise ValueError("Release classification does not match the tag")
        version = tuple(int(v or 0) for v in match.groups())
        if rc not in channels or version > channels[rc][0]:
            channels[rc] = (version, item)
    if not channels:
        raise ValueError("No published Grelot releases")
    if False in channels and True in channels and channels[True][0][:3] <= channels[False][0][:3]:
        del channels[True]
    return [channels[key][1] for key in sorted(channels)]


def payloads(release, manifest):
    tag = release["tag_name"]
    assets = {asset["name"]: asset["digest"] for asset in release["assets"]}
    checksum = "sha256:" + hashlib.sha256(manifest).hexdigest()
    if checksum != assets.get("SHA256SUMS.downloads"):
        raise ValueError("Unverified download manifest")
    sums = {}
    for line in manifest.decode("ascii").splitlines():
        digest, name = line.split("  ")
        if name in sums or not re.fullmatch("[a-f0-9]{64}", digest) or assets.get(name) != "sha256:" + digest:
            raise ValueError("Inconsistent release digests")
        sums[name] = digest
    version = tag[1:]
    pattern = rf"grelot_{re.escape(version)}-([1-9][0-9]*)_debian-13-amd64\.deb"
    revisions = [m[1] for file in sums if (m := re.fullmatch(pattern, file))]
    if len(revisions) != 1:
        raise ValueError("Expected one Debian revision")
    suffix = f"{version}-{revisions[0]}"
    pairs = {os: [f"{pkg}_{suffix}_{os}-amd64.deb" for pkg in ("grelot", "grelotctl")]
             for os in DISTRIBUTIONS}
    if set(sums) != {f"grelot-{version}.tar.gz", *sum(pairs.values(), [])}:
        raise ValueError("Incomplete or mismatched download set")
    return pairs, sums


def download_html(release, manifest):
    tag = release["tag_name"]
    pairs, sums = payloads(release, manifest)
    kind = "Pre-release" if release["prerelease"] else "Stable"
    base = f"https://github.com/{REPO}/releases"
    url = f"{base}/download/{tag}"
    parts = [f'<article class="release" data-version="{tag}" data-kind="{kind}">',
             f'<h3><span>{kind}</span> <a href="{base}/tag/{tag}">{tag} ↗</a></h3>']
    for distro, files in pairs.items():
        check = "printf '%s\\n' " + " \\\n  ".join(f"'{sums[f]}  {f}'" for f in files)
        command = check + " | sha256sum --check - &&\nsudo apt install " + " ".join("./" + f for f in files)
        parts.append(f'<section class="packages" data-system="{distro}"><h4>{DISTRIBUTIONS[distro]}</h4>')
        parts.append('<div class="files">')
        for name, file in zip(("grelot", "grelotctl"), files):
            parts.append(f'<a href="{url}/{file}" class="button package">{icon("download")}{name} .deb</a>')
        parts.append(f'<a class="text-link" href="{url}/SHA256SUMS.downloads">SHA-256 checksums ↗</a></div>')
        parts.append('<p>Download both packages into an empty folder. In that folder, verify both files and install them.</p>')
        parts.append(f'<div class="command"><button class="copy" type="button" hidden>Copy commands</button>'
                     f'<pre tabindex="0"><code>{html.escape(command)}</code></pre></div></section>')
    parts.append(f'<a href="{url}/grelot-{tag[1:]}.tar.gz">Source archive ↗</a></article>')
    return "\n".join(parts)


def icon(name):
    return f'<svg class="icon" aria-hidden="true"><use href="#i-{name}"></use></svg>'


def chime_button(name, compact):
    # Draw the waveform from the actual chime. No audio download until a visitor presses Play.
    with wave.open(str(SOUNDS / (name + ".wav")), "rb") as sound:
        if sound.getsampwidth() != 2:
            raise ValueError("Expected signed 16-bit audio")
        samples = array("h", sound.readframes(sound.getnframes()))
    step = len(samples) // 25
    peaks = [max(map(abs, samples[i*step:(i+1)*step])) for i in range(25)]
    bars = []
    for i, peak in enumerate(peaks):
        h = 2 + round(21 * (peak / max(peaks)) ** .5)
        bars.append(f'<rect x="{4*i}" y="{(24-h)/2}" width="2.2" height="{h}" rx="1"/>')
    wave_svg = '<svg aria-hidden="true" class="wave" viewBox="0 0 99 24">' + "".join(bars) + "</svg>"
    end = wave_svg if compact else f'<small>{CHIMES[name]}</small>'
    return (f'<button type="button" class="listen {CHIMES[name]}" data-chime="{name}" '
            f'aria-label="Play {name.title()}, {CHIMES[name]} urgency">'
            f'<span class="play">{icon("play")}</span>{name.title()}{end}</button>')


def build(dest, releases, get_manifest):
    dest.mkdir(parents=True, exist_ok=False)
    media = dest / "media"
    media.mkdir()
    copies = {HERE / name: dest / name for name in ("style.css", "site.js")}
    for name in ("grelot.svg", "nightfall.webp", "grelot-nightfall.mp4"):
        copies[PROJECT / "assets" / name] = media / ("preview.webp" if name == "nightfall.webp" else name)
    for name in ("nightfall.webp", "resonance.webp", "social.png", "nightfall.vtt", "scene-10.webp", "scene-14.webp"):
        copies[HERE / "media" / name] = media / name
    for name in CHIMES:
        copies[SOUNDS / f"{name}.wav"] = media / f"{name}.wav"
    for src, out in copies.items():
        shutil.copyfile(src, out)
    page = (HERE / "index.html").read_text()
    page = page.replace("{{downloads}}", "\n".join(
        download_html(item, get_manifest(item["tag_name"])) for item in select_releases(releases)))
    for name in CHIMES:
        page = page.replace("{{" + name + "}}", chime_button(name, False))
        page = page.replace("{{mini-" + name + "}}", chime_button(name, True))
    page = re.sub(r"\{\{icon-([a-z-]+)\}\}", lambda m: icon(m[1]), page)
    if "{{" in page:
        raise ValueError("Unresolved site template")
    (dest / "index.html").write_text(page)


def gh(*args):
    return subprocess.check_output(["gh", *args])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New directory for the static site")
    args = parser.parse_args()
    pages = json.loads(gh("api", "--paginate", "--slurp", f"repos/{REPO}/releases?per_page=100"))
    with tempfile.TemporaryDirectory(dir=args.output.parent) as tmp:
        stage = Path(tmp) / "site"
        build(stage, [r for page in pages for r in page], lambda tag: gh(
            "release", "download", tag, "-R", REPO, "--pattern", "SHA256SUMS.downloads", "--output", "-"))
        if args.output.exists():
            parser.error("Choose an unused output directory")
        stage.rename(args.output)


if __name__ == "__main__":
    main()
