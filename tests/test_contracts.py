"""Check the real process boundaries without a notification service."""
import json
import os
from pathlib import Path
import subprocess as sp

from conftest import probe

DEBUG = {"G_DBUS_DEBUG": "all", "G_MESSAGES_DEBUG": "all", "RUST_BACKTRACE": "full"}
BIN = Path(os.environ["CARGO_TARGET_DIR"]) / "debug"


def test_offline_validation(tmp_path):
    env = dict(DEBUG, HOME=str(tmp_path), XDG_STATE_HOME=str(tmp_path / "state"))
    cfg = tmp_path / ".config/grelot/config.toml"
    cfg.parent.mkdir(parents=True)

    def invoke(*args, code=0, **extra):
        before = {p: p.stat().st_mtime_ns for p in tmp_path.rglob("*")}
        run = sp.run([BIN / "grelotctl", *args], env=env | extra, cwd=tmp_path,
                     timeout=3, capture_output=True, text=True)
        assert before == {p: p.stat().st_mtime_ns for p in tmp_path.rglob("*")}
        assert run.returncode == code
        assert not (run.stdout if code else run.stderr)
        output = run.stderr if code else run.stdout
        assert "PRIVATE" not in output
        if "--json" in args:
            assert len(output.splitlines()) == 1
            return json.loads(output)
        return output

    valid = ("config", "validate")
    assert invoke(*valid, "--json", code=8)["error"]["dbus_error"] is None
    assert invoke("--json", "PRIVATE", code=2)["error"]["category"] == "invalid_arguments"
    sample = Path("tests/fixtures/defaults.toml").read_bytes()
    cfg.write_bytes(sample)
    assert invoke(*valid) == ""
    for root in ("", "relative", str(tmp_path / ".config")):
        assert invoke("--json", *valid, XDG_CONFIG_HOME=root) == {"ok": True, "result": None}
    assert cfg.read_bytes() == sample
    cfg.write_text("[layout]\nmargin='PRIVATE'\n")
    message = invoke(*valid, code=8)
    problem = invoke(*valid, "--json", code=8)["error"]
    assert problem["message"] in message
    assert problem["category"] == "invalid_config" and problem["dbus_error"] is None
    for part in (str(cfg), "layout.margin", ":2:8", "integer", "256"):
        assert part in message
    daemon = sp.run([BIN / "grelot"], env=env, text=True, capture_output=True, timeout=3)
    assert daemon.returncode == 1 and not daemon.stdout and "PRIVATE" not in daemon.stderr
    assert problem["message"] in daemon.stderr
    for content in [b"layout.margin='PRIVATE", b"layout.miss='PRIVATE'", b"\xffPRIVATE"]:
        cfg.write_bytes(content)
        assert invoke(*valid, code=8)
    assert not (tmp_path / "state").exists()


def test_privacy_filters():
    env = os.environ | DEBUG
    result = sp.run([probe("privacy")], env=env, text=True, capture_output=True, timeout=5)
    assert result.returncode == 0 and not result.stdout
    assert "PRIVATE" not in result.stderr
    assert result.stderr.splitlines() == [
        "ERROR runtime panic Internal failure.",
        "WARN media decode_failed Image omitted.",
        "WARN media decode_failed Image omitted. repeats=6",
        "INFO storage retention_removed count=3",
        "DEBUG runtime dispatch count=1",
    ]
    for args in ([], ["--json"]):
        cli = sp.run([probe("cli_panic"), *args], env=env, text=True,
                     capture_output=True, timeout=3)
        assert cli.returncode == 1 and not cli.stdout and "PRIVATE" not in cli.stderr
        assert len(cli.stderr.splitlines()) == 1
        if args:
            assert json.loads(cli.stderr)["error"]["category"] == "failed"
        else:
            assert cli.stderr == "grelotctl: The operation failed.\n"


def test_diagnostic_backpressure():
    # Keep a pipe full or close its read end before starting the process.
    for closed in [False, True]:
        reader, writer = os.pipe()
        try:
            if closed:
                os.close(reader)
            else:
                os.set_blocking(writer, False)
                try:
                    while True:
                        os.write(writer, bytes(4096))
                except BlockingIOError:
                    os.set_blocking(writer, True)
            result = sp.run([probe("privacy"), "flood"], stdout=sp.PIPE, stderr=writer,
                            timeout=3)
            assert result.returncode == 0 and not result.stdout
        finally:
            os.close(writer)
            if not closed:
                os.close(reader)


def test_introspection():
    import xml.etree.ElementTree as ET

    standard, control = sp.check_output([probe("interfaces")], text=True, timeout=3).splitlines()
    expected = Path("tests/fixtures/interfaces.txt").read_text().splitlines()
    for xml, name, rows in [
        (standard, "org.freedesktop.Notifications", expected[1:8]),
        (control, "io.github.fixture_01.Grelot.Control1", expected[9:]),
    ]:
        interface, = ET.fromstring(xml)
        assert interface.tag == "interface" and interface.get("name") == name
        actual = []
        for member in interface:
            key = member.get("name")
            inputs, outputs = [], []
            for arg in member:
                assert arg.tag == "arg" and arg.get("direction") in ("in", "out")
                args = inputs if arg.get("direction") == "in" else outputs
                args.append(arg.attrib["type"])
            if member.tag == "signal":
                assert not inputs
                actual.append(f"{key} ({''.join(outputs)}) signal")
            else:
                assert member.tag == "method"
                actual.append(f"{key} ({''.join(inputs)}) ({''.join(outputs)})")
            if key == "GetServerInformation":
                assert [a.get("name") for a in member] == ["name", "vendor", "version", "spec_version"]
            if key == "Notify":
                assert [a.get("name") for a in member] == [
                    "app_name", "replaces_id", "app_icon", "summary", "body", "actions",
                    "hints", "expire_timeout", "id",
                ]
        assert sorted(actual) == sorted(rows)
