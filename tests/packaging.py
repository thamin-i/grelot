"""M12 installed-package probes in an isolated amd64 Linux root and i3 session."""

import asyncio
from contextlib import asynccontextmanager, closing, suppress
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess as sp
import sys
import xml.etree.ElementTree as ET

from dbus_next import MessageType, Variant
from dbus_next.service import ServiceInterface, method
from PIL import Image

os.environ.setdefault("CARGO_TARGET_DIR", "/usr")
import test_delivery as wire
from conftest import wait_for
from test_storage_runtime import committed, rows
from test_media import colors, streams, synth_wav

BIN = Path("/usr/bin")
CONTROL = "io.github.thamin_i.Grelot.Control1"
CONTROL_PATH = "/io/github/thamin_i/Grelot/Control1"
UPSTREAM, PACKAGE_VERSION = sp.check_output(
    [sys.executable, "scripts/release.py", "version"], text=True
).split()
DAEMON_EXAMPLES = Path("/usr/share/doc/grelot/examples")
ROOT = Path(os.environ["HOME"])


def test_log(case, **values):
    print(json.dumps({"case": case, **values}, sort_keys=True), flush=True)


def run(*arguments, env=None, ok=True, timeout=20):
    trial = sp.run(arguments, env=env, capture_output=True, timeout=timeout)
    if ok and trial.returncode:
        error = trial.stderr.decode(errors="replace").strip()
        raise AssertionError(f"{Path(arguments[0]).name} exited with {trial.returncode}\n{error}")
    return trial


def packages(root, version):
    return [root / f"{name}_{version}_amd64.deb" for name in ("grelotctl", "grelot")]


def dpkg(*arguments, ok=True):
    # Match desktop installs even in Ubuntu's minimized container, which drops
    # manuals and the opt-in D-Bus and i3 examples under /usr/share/doc.
    return run("dpkg", "--path-include=/usr/share/doc/grelot*",
               "--path-include=/usr/share/man/man1/grelot*", *arguments, ok=ok, timeout=45)


def runtime_dependencies():
    for binary in ("grelot", "grelotctl"):
        libraries = run("ldd", BIN / binary).stdout.decode()
        assert "not found" not in libraries
        declared = run("dpkg-query", "-W", "-f=${Depends}", binary).stdout.decode()
        test_log("AC03", binary=binary, declared=declared, linked=libraries.splitlines())


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def fingerprint(root):
    return {
        str(path.relative_to(root)): (
            stat.st_mode, stat.st_uid, stat.st_gid, digest(path),
        )
        for path in root.rglob("*")
        if path.is_file() and not path.is_symlink()
        for stat in [path.stat()]
    }


class Prior(ServiceInterface):
    def __init__(self):
        super().__init__(wire.STANDARD)
        self.received = 0

    @method()
    def GetServerInformation(self) -> "ssss":
        return ["Previous fixture", "Synthetic", "1.0.0", "1.3"]

    @method()
    def GetCapabilities(self) -> "as":
        return ["body"]

    @method()
    def Notify(self, app: "s", replaces: "u", icon: "s", summary: "s", body: "s",
               actions: "as", hints: "a{sv}", duration: "i") -> "u":
        self.received += 1
        return self.received


async def take(bus, name):
    assert (await wire.bus_call(bus, "RequestName", "su", [name, 4])).body == [1]


async def release(bus, name):
    assert (await wire.bus_call(bus, "ReleaseName", "s", [name])).body == [1]


async def cli(*arguments, env=None):
    child = await asyncio.create_subprocess_exec(
        BIN / "grelotctl", *arguments, env=env,
        stdout=sp.PIPE, stderr=sp.PIPE,
    )
    out, err = await asyncio.wait_for(child.communicate(), 8)
    return child.returncode, out, err


async def control(bus, name, signature="", body=None):
    return await wire.exchange(bus, name, signature, body, destination=CONTROL,
                               path=CONTROL_PATH, interface=CONTROL)


async def server(bus, expected):
    result = await wire.exchange(bus, "GetServerInformation")
    assert result.body == ["Grelot", "Thamin", expected, "1.3"], result.body
    for name, path in [(wire.STANDARD, wire.PATH), (CONTROL, CONTROL_PATH)]:
        reply = await wire.exchange(bus, "Introspect", destination=name, path=path,
                                    interface="org.freedesktop.DBus.Introspectable")
        root = ET.fromstring(reply.body[0])
        assert root.find(f"interface[@name='{name}']") is not None
    assert await wire.owner(bus, CONTROL) == await wire.owner(bus)


@asynccontextmanager
async def daemon(bus, env):
    proc = await asyncio.create_subprocess_exec(BIN / "grelot", env=env,
                                               stdout=sp.PIPE, stderr=sp.PIPE)
    try:
        assert await wire.until(lambda: wire.owner(bus), seconds=10)
        yield proc
    finally:
        if proc.returncode is None:
            proc.terminate()
        out, err = await asyncio.wait_for(proc.communicate(), 10)
        assert not out and b"PRIVATE" not in err and proc.returncode == 0


def environment(root, **values):
    root.mkdir(exist_ok=True, parents=True, mode=0o700)
    env = os.environ | {"HOME": str(root), "GDK_BACKEND": "x11"} | values
    return env


def config(home, override=None):
    root = override or home / ".config"
    path = root / "grelot/config.toml"
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    path.write_text('pending.persistent=true\npending.recovery="silent"\nanimation.enabled=false\n')
    return path


async def xdg(bus, base):
    base.mkdir()
    for key, value in (("unset", None), ("empty", ""), ("relative", "ignored"), ("absolute", "absolute")):
        home = base / key
        env = environment(home)
        explicit_config = home / "settings" if key == "absolute" else None
        state = home / "state" if key == "absolute" else home / ".local/state"
        chosen = config(home, explicit_config)
        for setting, path in (("XDG_CONFIG_HOME", explicit_config), ("XDG_STATE_HOME", state)):
            if value is None:
                env.pop(setting, None)
            else:
                env[setting] = str(path) if key == "absolute" else value
        offline = env.copy()
        offline.pop("DISPLAY", None)
        offline["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/missing-session-bus"
        assert await cli("config", "validate", env=offline) == (0, b"", b"")
        chosen.write_text(chosen.read_text() + 'unknown.setting=true\n')
        assert (await cli("config", "validate", env=offline))[0] == 8
        config(home, explicit_config)
        async with daemon(bus, env):
            await server(bus, UPSTREAM)
            wire.new_id(await wire.notify(bus, "State-root fixture"))
            database = state / "grelot/pending.sqlite3"
            assert len(await committed(database, lambda records: len(records) == 1)) == 1
            assert database.stat().st_mode & 0o777 == 0o600
        assert not (home / "ignored").exists()
    test_log("AC05", roots=["absolute", "unset", "empty", "relative"])


async def switch_and_upgrade(bus, other, pkg_root, base):
    prior_version, = {
        version
        for path in pkg_root.glob("grelot_*_amd64.deb")
        if (version := run("dpkg-deb", "-f", path, "Version").stdout.decode().strip()) != PACKAGE_VERSION
    }
    run("dpkg", "--compare-versions", prior_version, "lt", PACKAGE_VERSION)
    prior_upstream = prior_version.rsplit("-", 1)[0].replace("~", "-")
    older = packages(pkg_root, prior_version)
    candidate = packages(pkg_root, PACKAGE_VERSION)
    former = Prior()
    other.export(wire.PATH, former)
    await take(other, wire.STANDARD)
    prior_owner = await wire.owner(bus)
    home = base / "session"
    env = environment(home, XDG_STATE_HOME=str(home / "state"), XDG_CONFIG_HOME=str(home / ".config"))
    config(home)
    (home / ".config/i3").mkdir()
    i3_config = home / ".config/i3/config"
    i3_config.write_text("# existing graphical startup\n")
    activation = home / ".local/share/dbus-1/services/org.freedesktop.Notifications.service"
    activation.parent.mkdir(parents=True)
    activation.write_text("[D-BUS Service]\nName=org.freedesktop.Notifications\nExec=/bin/false\n")
    before = fingerprint(home)
    # Exercise the actual candidate CLI alone before installing the previous pair.
    dpkg("-i", candidate[0])
    assert not (BIN / "grelot").exists()
    assert run(BIN / "grelotctl", "--version").stdout.decode().strip() == f"grelotctl {UPSTREAM}"
    assert (await cli("send", "Independent candidate CLI", env=env))[0] == 0
    assert former.received == 1 and await wire.owner(bus) == prior_owner
    dpkg("--purge", "grelotctl")
    former.received = 0
    dpkg("-i", older[0])
    assert await wire.owner(bus) == prior_owner and not (BIN / "grelot").exists()
    assert await cli("config", "validate", env=env | {"DISPLAY": "", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/missing"}) == (0, b"", b"")
    assert (await cli("send", "Other provider", env=env))[0] == 0 and former.received == 1
    assert (await cli("status", env=env))[0] != 0 and await wire.owner(bus, CONTROL) is None
    assert not list(Path("/usr/share/dbus-1/services").glob("*Grelot*"))
    test_log("AC04", independent_delivery=True, nonactivating=True)
    mismatch = dpkg("-i", candidate[1], ok=False)
    assert mismatch.returncode and b"dependency problems" in mismatch.stderr
    dpkg("-i", *older)
    assert await wire.owner(bus) == prior_owner and fingerprint(home) == before
    attempt = await asyncio.create_subprocess_exec(BIN / "grelot", env=env, stdout=sp.PIPE, stderr=sp.PIPE)
    assert await asyncio.wait_for(attempt.communicate(), 10)
    assert attempt.returncode != 0 and await wire.owner(bus, CONTROL) is None
    test_log("AC06", homes_unchanged=True, prior_owner_unchanged=True)
    await release(other, wire.STANDARD)
    original_config = i3_config.read_bytes()
    saved_activation = activation.with_suffix(".service.disabled")
    activation.rename(saved_activation)
    i3_config.write_text("exec --no-startup-id /usr/bin/grelot\n")
    stored = home / "state/grelot/pending.sqlite3"
    picture = base / "photo.png"
    image = Image.effect_noise((1600, 800), 40).convert("RGB")
    image.paste((17, 100, 204), (0, 0, 1100, 800))
    image.save(picture)
    tone = synth_wav(base / "tone.wav", 48000, 4, channels=2)
    async with daemon(bus, env) as old:
        await server(bus, prior_upstream)
        wire.new_id(await wire.notify(bus, "Before confirmed purge"))
        await committed(stored, lambda records: len(records) == 1)
        assert (await control(bus, "PurgePending", "b", [True])).body == [1]
        wire.new_id(await wire.notify(bus, "Eligible survivor"))
        await committed(stored, lambda records: len(records) == 1 and records[0][2] == "Eligible survivor")
        snapshot = fingerprint(home)
        original = Path(f"/proc/{old.pid}/exe").stat()
        original_owner = await wire.owner(bus)
        dpkg("-i", *candidate)
        assert fingerprint(home) == snapshot and old.returncode is None
        assert await wire.owner(bus) == original_owner
        assert (await cli("status", "--json", env=env))[0] == 0
        assert run(BIN / "grelotctl", "--version").stdout.decode().strip() == f"grelotctl {UPSTREAM}"
        assert run(BIN / "grelot", "--version").stdout.decode().strip() == f"grelot {UPSTREAM}"
        await server(bus, prior_upstream)
        assert (BIN / "grelot").stat().st_ino != original.st_ino
        matching_children = set()

        async def sample_children():
            while True:
                for children_file in Path(f"/proc/{old.pid}/task").glob("*/children"):
                    with suppress(OSError):
                        for child in children_file.read_text().split():
                            proc = Path("/proc") / child
                            if b"--decode-media-v1" in (proc / "cmdline").read_bytes():
                                matching_children.add((proc / "exe").stat().st_ino)
                await asyncio.sleep(.001)

        observer = asyncio.create_task(sample_children())
        try:
            revision = wire.new_id(await wire.notify(bus, "Media after upgrade", hints={
                "image-path": Variant("s", str(picture)), "sound-file": Variant("s", str(tone)),
                "transient": Variant("b", True),
            }))
            async def seen_child():
                return matching_children
            assert await wire.until(seen_child, seconds=5) == {original.st_ino}
            await streams(1)
            with wire.X11() as display:
                wait_for(lambda: any(
                    colors(display, window)[0x1164CC] > 4
                    for window in wire.mapped_windows()
                ))
            assert (await wire.exchange(bus, "CloseNotification", "u", [revision])).body == []
        finally:
            observer.cancel()
            with suppress(asyncio.CancelledError):
                await observer
        assert matching_children == {original.st_ino}
    async with daemon(bus, env):
        await server(bus, UPSTREAM)
        assert [row[2] for row in rows(stored)] == ["Eligible survivor"]
    test_log("AC08", paired_upgrade=True, compatible_cli=True, matching_decoder_inode=True, explicit_restart=True)
    dpkg("-i", *older)
    assert (await cli("config", "validate", env=env))[0] == 0
    async with daemon(bus, env):
        await server(bus, prior_upstream)
        assert [row[2] for row in rows(stored)] == ["Eligible survivor"]
    test_log("AC10", purge_retained=True, compatible_survivor=True)
    dpkg("-i", *candidate)
    runtime_dependencies()
    await xdg(bus, base / "xdg")
    await migrations(bus, base / "migrations")
    await activate(base / "activation")
    await explicit_i3(bus)
    i3_config.write_bytes(original_config)
    saved_activation.rename(activation)
    assert all(fingerprint(home)[part] == before[part] for part in (
        str(i3_config.relative_to(home)), str(activation.relative_to(home)),
    ))
    state = fingerprint(home)
    await take(other, wire.STANDARD)
    prior_owner = await wire.owner(bus)
    dpkg("--remove", "grelot", "grelotctl")
    assert fingerprint(home) == state and await wire.owner(bus) == prior_owner
    dpkg("-i", *candidate)
    dpkg("--purge", "grelot", "grelotctl")
    assert fingerprint(home) == state and await wire.owner(bus) == prior_owner
    client = await asyncio.create_subprocess_exec(
        "notify-send", "Previous provider restored", stdout=sp.PIPE, stderr=sp.PIPE,
    )
    _, error = await asyncio.wait_for(client.communicate(), 10)
    assert client.returncode == 0, error
    assert former.received == 2
    test_log("AC11", remove=True, package_purge=True, restored_startup=True, restored_independent_client=True)


async def explicit_i3(bus):
    examples = ROOT / "examples"
    examples.mkdir()
    sample_i3 = examples / "i3.conf"
    sample_i3.write_text(
        "# i3 config file (v4)\nset $mod Mod4\n"
        + (DAEMON_EXAMPLES / "grelot.conf").read_text()
    )
    run("i3", "-C", "-c", sample_i3)
    settings = examples / "config"
    default_file = settings / "grelot/config.toml"
    default_file.parent.mkdir(parents=True)
    shutil.copyfile(DAEMON_EXAMPLES / "defaults.toml", default_file)
    offline = environment(examples, DISPLAY="", DBUS_SESSION_BUS_ADDRESS="unix:path=/missing",
                          XDG_CONFIG_HOME=str(settings))
    assert (await cli("config", "validate", env=offline))[0] == 0
    locker = DAEMON_EXAMPLES / "grelot-lock.py"
    compile(locker.read_bytes(), str(locker), "exec")
    assert '"thamin_i"' in locker.read_text()
    i3 = await asyncio.create_subprocess_exec(
        "i3-msg", "exec --no-startup-id /usr/bin/grelot", stdout=sp.PIPE, stderr=sp.PIPE,
    )
    await asyncio.wait_for(i3.communicate(), 5)
    assert i3.returncode == 0
    await wire.until(lambda: wire.owner(bus), seconds=10)
    await server(bus, UPSTREAM)
    owner_name = await wire.owner(bus)
    credentials = await wire.bus_call(bus, "GetConnectionUnixProcessID", "s", [owner_name])
    os.kill(credentials.body[0], signal.SIGTERM)
    async def stopped():
        return await wire.owner(bus) is None
    await wire.until(stopped, seconds=10)
    test_log("AC07", explicit_i3=True, shipped_examples_validated=True)


async def migrations(bus, base):
    for fixture in ("new", "interrupted", "invalid-schema", "unsupported", "corrupt"):
        home = base / fixture
        state = home / "state"
        env = environment(home, XDG_STATE_HOME=str(state), XDG_CONFIG_HOME=str(home / ".config"))
        config(home)
        path = state / "grelot/pending.sqlite3"
        path.parent.mkdir(parents=True, mode=0o700)
        if fixture == "corrupt":
            path.write_bytes(b"synthetic unreadable SQLite database")
        else:
            with closing(sqlite3.connect(path)) as db:
                db.execute("VACUUM")
                if fixture == "unsupported":
                    db.execute("PRAGMA user_version=9")
                if fixture == "invalid-schema":
                    db.executescript("CREATE TABLE previous (value TEXT); INSERT INTO previous VALUES ('preserved')")
                db.commit()
        path.chmod(0o600)
        prior = digest(path)
        if fixture == "interrupted":
            with closing(sqlite3.connect(path)) as reader:
                reader.execute("BEGIN")
                reader.execute("SELECT COUNT(*) FROM sqlite_schema").fetchone()
                proc = await asyncio.create_subprocess_exec(BIN / "grelot", env=env, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
                try:
                    wait_for(lambda: path.with_name("pending.sqlite3-journal").exists(), 5)
                    proc.send_signal(signal.SIGKILL)
                    await proc.wait()
                finally:
                    if proc.returncode is None:
                        proc.kill()
                        await proc.wait()
            with closing(sqlite3.connect(path)) as db:
                assert db.execute("PRAGMA user_version").fetchone() == (0,)
                assert db.execute("SELECT COUNT(*) FROM sqlite_schema").fetchone() == (0,)
        async with daemon(bus, env):
            wire.new_id(await wire.notify(bus, "Valid after storage fixture"))
            if fixture in ("new", "interrupted"):
                await committed(path, lambda entries: len(entries) == 1)
                with closing(sqlite3.connect(path)) as db:
                    assert db.execute("PRAGMA user_version").fetchone() == (1,)
        if fixture in ("invalid-schema", "unsupported", "corrupt"):
            assert digest(path) == prior
        if fixture == "invalid-schema":
            with closing(sqlite3.connect(path)) as db:
                assert db.execute("SELECT value FROM previous").fetchall() == [("preserved",)]
    test_log("AC09", migrated=True, interrupted_rolled_back=True, unsupported_untouched=True, corrupt_untouched=True)


async def activate(base):
    base.mkdir()
    # Service registration is opt-in. The desktop bus started with this
    # fixture's XDG data and DISPLAY, so export Xauthority to the new bus.
    for case in ("missing-display", "competing-owner", "activation"):
        root = base / case
        directories = root / "services"
        directories.mkdir(parents=True)
        service = directories / "org.freedesktop.Notifications.service"
        shutil.copyfile(DAEMON_EXAMPLES / service.name, service)
        if case == "competing-owner":
            initial = digest(service)
            attempted = run("sh", "-ec", 'set -C; cat "$1" > "$2"', "fixture",
                            DAEMON_EXAMPLES / service.name, service, ok=False)
            assert attempted.returncode and digest(service) == initial
            test_log("AC07", conflicting_entry_preserved=True)
        env = os.environ.copy()
        bus_env = {key: value for key, value in env.items() if key not in ("DISPLAY", "XAUTHORITY")}
        from test_delivery import private_bus
        with private_bus(root / "bus", bus_env, activation=False,
                         service_directory=directories) as (_, address):
            env["DBUS_SESSION_BUS_ADDRESS"] = address
            if case != "missing-display":
                xauthority = Path(env["XAUTHORITY"])
                assert xauthority.is_absolute() and xauthority.is_file()
                run("dbus-update-activation-environment", "DISPLAY", "XAUTHORITY", env=env)
            async with wire.clients(address, count=2) as (observer, competitor):
                assert (await cli("status", env=env))[0] != 0 and await wire.owner(observer) is None
                if case == "competing-owner":
                    previous = Prior()
                    competitor.export(wire.PATH, previous)
                    await take(competitor, wire.STANDARD)
                    assert (await cli("send", "Prior fixture", env=env))[0] == 0 and previous.received == 1
                    assert await wire.owner(observer, CONTROL) is None
                else:
                    rc, _, _ = await cli("send", "Activation fixture", env=env)
                    if case == "missing-display":
                        assert rc != 0 and await wire.owner(observer, CONTROL) is None
                    else:
                        assert rc == 0
                        await server(observer, UPSTREAM)
    test_log("AC07", standard_only=True, absent_display_rejected=True, competing_owner_preserved=True)


async def main():
    wire.BIN = BIN
    wire.CONTROL = CONTROL
    wire.CONTROL_PATH = CONTROL_PATH
    pkg_root = Path(sys.argv[1])
    async with wire.clients(count=2) as (bus, other):
        if sys.argv[2] == "candidate-only":
            dpkg("-i", *packages(pkg_root, PACKAGE_VERSION))
            await xdg(bus, ROOT / "xdg")
            await migrations(bus, ROOT / "migrations")
            await activate(ROOT / "activation")
            await explicit_i3(bus)
        else:
            assert sys.argv[2] == "upgrade-and-rollback"
            await switch_and_upgrade(bus, other, pkg_root, ROOT)


if __name__ == "__main__":
    if os.environ.get("GRELOT_M12_ISOLATED") != "1":
        raise SystemExit("use the disposable installed-package fixture")
    asyncio.run(main())
