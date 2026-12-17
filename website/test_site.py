"""Run with python3 -m unittest discover -s website, offline."""

from hashlib import sha256
from html.parser import HTMLParser
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from build import build, payloads, select_releases


def release(tag, **extra):
    return {"tag_name": tag, "prerelease": "-rc." in tag, "draft": False, **extra}


def fixture(version="2.1.0", revision=3, rename=lambda s: s):
    names = [f"grelot-{version}.tar.gz"]
    for distro in ("debian-13", "ubuntu-26.04"):
        for package in ("grelot", "grelotctl"):
            names.append(rename(f"{package}_{version}-{revision}_{distro}-amd64.deb"))
    sums = {name: sha256(name.encode()).hexdigest() for name in names}
    manifest = "".join(f"{digest}  {name}\n" for name, digest in sums.items()).encode()
    sums["SHA256SUMS.downloads"] = sha256(manifest).hexdigest()
    assets = [{"name": name, "digest": "sha256:" + digest} for name, digest in sums.items()]
    return release("v" + version, assets=assets), manifest


class Downloads(unittest.TestCase):
    def test_numeric_order_and_unpublished_releases(self):
        rc = release("v1.11.0-rc.10")
        stable = release("v1.10.0")
        pool = [rc, release("v1.11.0-rc.2"), release("v1.9.9"), stable,
                release("v2.0.0", draft=True), release('v1.11.0"><script>')]
        self.assertEqual(select_releases(pool), [stable, rc])
        self.assertEqual(select_releases([rc]), [rc])
        self.assertEqual(select_releases([stable, release("v1.10.0-rc.4")]), [stable])

    def test_invalid_channels(self):
        for pool in ([], [release("v1.2.3", draft=True)],
                     [release("v1.2.3", prerelease=True)], [release("v1.2.3-rc.1", prerelease=False)]):
            with self.subTest(pool=pool), self.assertRaises(ValueError):
                select_releases(pool)

    def test_asset_or_manifest_changed(self):
        item, manifest = fixture()
        with self.assertRaises(ValueError):
            payloads(item, manifest + b"\n")
        item["assets"][0]["digest"] = "sha256:" + "0"*64
        with self.assertRaises(ValueError):
            payloads(item, manifest)

    def test_missing_package(self):
        item, manifest = fixture()
        del item["assets"][1]
        with self.assertRaises(ValueError):
            payloads(item, manifest)

    def test_mixed_versions_revisions_and_platforms(self):
        for old, new in (("2.1.0", "2.1.1"), ("-3_", "-4_"), ("amd64", "arm64"),
                         ("ubuntu-26.04", "debian-13"), ("grelotctl", "other")):
            with self.subTest(new=new), self.assertRaises(ValueError):
                payloads(*fixture(rename=lambda s: s.replace(old, new) if "grelotctl" in s else s))


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids = []
        self.links = []

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key == "id":
                self.ids.append(value)
            if key in ("href", "src", "poster", "for", "aria-labelledby"):
                self.links.append((key, value))


class Site(unittest.TestCase):
    def test_build_both_channels_without_private_files(self):
        rc, preview = fixture("2.2.0-rc.1")
        stable, production = fixture()
        manifests = {"v2.2.0-rc.1": preview, "v2.1.0": production}
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "public"
            build(root, [rc, stable, release("v4.0.0", draft=True)], manifests.__getitem__)
            self.assertEqual({p.name for p in root.iterdir()}, {"index.html", "style.css", "site.js", "media"})
            self.assertEqual({p.name for p in (root / "media").iterdir()}, {
                "nightfall.webp", "social.png", "resonance.webp", "scene-10.webp", "scene-14.webp",
                "nightfall.vtt", "grelot.svg", "preview.webp", "grelot-nightfall.mp4",
                "droplet.wav", "halo.wav", "meteor.wav"})
            html = (root / "index.html").read_text()
            self.assertNotIn("{{", html)
            self.assertNotIn("v4.0.0", html)
            self.assertLess(html.index("Stable"), html.index("Pre-release"))
            self.assertEqual(html.count("sudo apt install"), 4)
            self.assertEqual(html.count("sha256sum --check - &amp;&amp;"), 4)
            for tag, manifest in manifests.items():
                for line in manifest.decode().splitlines():
                    digest, name = line.split("  ")
                    self.assertIn(f"/download/{tag}/{name}", html)
                    if name.endswith(".deb"):
                        self.assertIn(f"{digest}  {name}", html)
            page = Page()
            page.feed(html)
            self.assertEqual(len(page.ids), len(set(page.ids)))
            for key, url in page.links:
                if key in ("for", "aria-labelledby") or url.startswith("#"):
                    self.assertIn(url.removeprefix("#"), page.ids)
                elif url.startswith("https://"):
                    self.assertEqual(key, "href")
                    self.assertTrue(url.startswith(("https://github.com/thamin-i/grelot",
                                                    "https://thamin-i.github.io/grelot/")))
                else:
                    self.assertTrue((root / url).is_file(), url)
