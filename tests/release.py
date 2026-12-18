"""Offline release contract tests. Never call GitHub or install packages."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import release


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.version = release.Version.parse("1.2.3~rc.6-2")
        self.ref = "refs/tags/v1.2.3-rc.6"

    def test_versions(self):
        self.assertEqual(self.version.tag, "v1.2.3-rc.6")
        self.assertTrue(self.version.prerelease)
        self.assertEqual(self.version.download("grelot", "debian-13-amd64"),
                         "grelot_1.2.3-rc.6-2_debian-13-amd64.deb")
        stable = release.Version.parse("1.2.3-1")
        self.assertEqual(stable.tag, "v1.2.3")
        self.assertFalse(stable.prerelease)
        for bad in ["1.2-1", "1.02.3-1", "1.2.3-rc.3-1", "1.2.3~rc.0-1", "1.2.3-0", "1.2.3+1-1"]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                release.Version.parse(bad)

    def test_cargo_disagreement(self):
        wrong = release.Version.parse("9.8.7-1")
        with patch.object(release, "versions", return_value=[wrong]), self.assertRaises(ValueError):
            release.current()

    @patch.dict(os.environ, GITHUB_REF_PROTECTED="true")
    @patch("release.api")
    @patch("release.subprocess.run")
    @patch("release.output", return_value="abc")
    def test_eligibility(self, output, run, api):
        good = dict(event="push", head_branch="main", head_sha="abc", conclusion="success",
                    html_url="CI")
        api.return_value = {"workflow_runs": [good]}
        gate = release.validate_run
        gate(self.version, "push", self.ref, "abc")
        gate(self.version, "workflow_dispatch", "refs/heads/main", "abc")
        for event, ref in [("push", "refs/tags/v1.2.3"), ("push", "refs/tags/v1.2.3-rc.6-extra"),
                           ("push", "refs/heads/main"), ("workflow_dispatch", self.ref)]:
            with self.assertRaises(ValueError):
                gate(self.version, event, ref, "abc")
        for results in [[], [dict(good, conclusion="failure")], [dict(good, head_sha="stale")],
                        [dict(good, event="pull_request")], [dict(good, head_branch="topic")]]:
            api.return_value = {"workflow_runs": results}
            with self.assertRaises(ValueError):
                gate(self.version, "push", self.ref, "abc")
        run.side_effect = subprocess.CalledProcessError(1, ["git"])
        with self.assertRaises(subprocess.CalledProcessError):
            gate(self.version, "push", self.ref, "abc")
        with patch.dict(os.environ, GITHUB_REF_PROTECTED="false"), self.assertRaises(ValueError):
            gate(self.version, "push", self.ref, "abc")

    def inputs(self, version):
        archive = self.root / "source" / version.archive
        archive.parent.mkdir()
        archive.write_bytes(b"source")
        for target in release.TARGETS.values():
            path = self.root / target
            path.mkdir()
            rows = []
            for package in release.PACKAGES:
                file = path / version.native(package)
                file.write_bytes(f"{target}-{package}".encode())
                rows.append(f"{release.digest(file)}  {file.name}\n")
            (path / "qualified.sha256").write_text("".join(sorted(rows, key=lambda row: row[66:])))
        return release.digest(archive)

    def test_compare_independent_builds(self):
        version = release.Version.parse("1.0.0-1")
        sha = self.inputs(version)
        first, second = self.root / "first", self.root / "second"
        for dest in (first, second):
            release.assemble(version, self.root, dest, sha)
        release.compare(version, first / "assets", second / "assets")
        with self.assertRaises(ValueError):
            release.compare(version, first / "assets", first / "assets")

        # A second build can be internally consistent yet differ from the first.
        other = second / "assets"
        name = "grelotctl_1.0.0-1_debian-13-amd64.deb"
        (other / name).write_bytes(b"changed build path")
        for manifest, contents in release.manifests(version, other).items():
            (other / manifest).write_text(contents)
        release.verify(version, other)
        with self.assertRaisesRegex(ValueError, name):
            release.compare(version, first / "assets", other)

    def test_tampering(self):
        dest = self.root / "candidate"
        sha = self.inputs(self.version)
        with self.assertRaises(ValueError):
            release.assemble(self.version, self.root, self.root / "wrong", "0" * 64)
        release.assemble(self.version, self.root, dest, sha)
        assets = dest / "assets"
        self.assertEqual(len(release.verify(self.version, assets)), 7)
        for file in assets.iterdir():
            original = file.read_bytes()
            file.write_bytes(original + b"!")
            with self.subTest(file=file.name), self.assertRaises(ValueError):
                release.verify(self.version, assets)
            file.write_bytes(original)
        (assets / "unexpected").write_text("extra")
        with self.assertRaises(ValueError):
            release.verify(self.version, assets)
        (self.root / "debian-13-amd64" / self.version.native("grelot")).write_bytes(b"changed")
        with self.assertRaises(ValueError):
            release.assemble(self.version, self.root, self.root / "bad", sha)

    @patch("release.api")
    @patch("release.output")
    @patch("release.subprocess.run")
    def test_draft_only(self, run, output, api):
        for version in [self.version, release.Version.parse("1.2.3-1")]:
            self.root = self.root / version.tag
            self.root.mkdir()
            dest = self.root / "candidate"
            release.assemble(version, self.root, dest, self.inputs(version))
            with patch.dict(os.environ, GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF="refs/heads/main"):
                with self.assertRaises(ValueError):
                    release.draft(version, dest)
            run.assert_not_called()
            output.return_value = json.dumps(dict(isDraft=True, tagName=version.tag,
                                                  isPrerelease=version.prerelease, databaseId=42))
            api.return_value = [{"name": p.name, "digest": "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest()}
                                for p in (dest / "assets").iterdir()]
            with patch.dict(os.environ, GITHUB_EVENT_NAME="push", GITHUB_REF="refs/tags/" + version.tag):
                release.draft(version, dest)
                command = run.call_args.args[0]
                self.assertEqual(command[:4], ["gh", "release", "create", version.tag])
                self.assertIn("--draft", command)
                self.assertIn("--verify-tag", command)
                self.assertEqual("--prerelease" in command, version.prerelease)
                api.return_value.pop()
                with self.assertRaises(ValueError):
                    release.draft(version, dest)
            run.reset_mock()


if __name__ == "__main__":
    unittest.main()
