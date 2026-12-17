"""M09 uses independent clients, isolated X11 and synthetic notification bodies."""
import asyncio
from contextlib import contextmanager
import json
import os
from pathlib import Path
import pty
import re
import signal
import subprocess as sp
import time

from dbus_next import NameFlag, Variant
from dbus_next.constants import PropertyAccess
from dbus_next.service import ServiceInterface, dbus_property, method, signal as dbus_signal
import pytest

from conftest import stop, tool, wait_for
from test_audio import audio_server
from test_control_runtime import app_focus, control, ctl, denied, focused, let_status, named, result, target
from test_delivery import BIN, CONTROL, ERR, X11, clients, daemon, environment, exchange, mapped_windows, private_bus, until
from test_media import synth_wav
from test_presentation import click, handler_environment, large_desktop, listen, move, rectangle, send, wait_signals

LOGIN = "org.freedesktop.login1"
MANAGER = LOGIN + ".Manager"
SESSION = LOGIN + ".Session"
ROOT = "/org/freedesktop/login1"


async def state(bus, hold):
    return result(await control(bus, "CheckHold", "s", hold))[0]


async def release(bus, hold):
    assert result(await control(bus, "Unlock", "s", hold)) == []


async def acquire(bus, hold):
    assert result(await control(bus, "LockWithId", "s", hold)) == [hold]


def located(side, urgency=1):
    return {"x": Variant("i", 200 if side == "left" else 1400),
            "y": Variant("i", 400), "urgency": Variant("y", urgency)}


@contextmanager
def two_outputs(tmp_path, monkeypatch):
    cfg = ("fake-outputs 960x1080+0+0,960x1080+960+0\n"
           "workspace 11 output fake-0\nworkspace 12 output fake-1\n")
    with large_desktop(tmp_path, i3_extra=cfg) as env:
        monkeypatch.setenv("DISPLAY", env["DISPLAY"])
        tool("xrandr", "--setmonitor", "fake-0", "960/240x1080/270+0+0", "none")
        tool("xrandr", "--setmonitor", "fake-1", "960/240x1080/270+960+0", "screen")
        tool("i3-msg", "workspace", "11")
        sockets = tool("i3", "--get-socketpath")
        assert sockets.startswith("/")
        yield sockets


def mapped_sides():
    return ["left" if rectangle(window)[0] < 960 else "right" for window in mapped_windows()]


def i3_cmd(command, socket=None):
    cmd = ["i3-msg"]
    if socket is not None:
        cmd.extend(["-s", socket])
    payload = json.loads(tool(*cmd, command))
    assert all(reply.get("success", False) for reply in payload), payload


def i3_path(value):
    if value is None:
        tool("xprop", "-root", "-remove", "I3_SOCKET_PATH")
    else:
        tool("xprop", "-root", "-f", "I3_SOCKET_PATH", "8s", "-set", "I3_SOCKET_PATH", value)


def map_x(display, x=50, y=80, *, floating=False, focus=True):
    window = display.keyboard(mapped=False)
    if floating:
        tool("xprop", "-id", hex(window), "-f", "_NET_WM_WINDOW_TYPE", "32a", "-set",
             "_NET_WM_WINDOW_TYPE", "_NET_WM_WINDOW_TYPE_DIALOG")
    display.x.XMapWindow(display.display, window)
    display.x.XSync(display.display, 0)
    if focus:
        app_focus(window)
    if floating:
        tool("xdotool", "windowmove", str(window), str(x), str(y))
    return window


def x11_fullscreen(window, enabled):
    if enabled:
        tool("xprop", "-id", hex(window), "-f", "_NET_WM_STATE", "32a", "-set",
             "_NET_WM_STATE", "_NET_WM_STATE_FULLSCREEN")
    else:
        tool("xprop", "-id", hex(window), "-remove", "_NET_WM_STATE")


@pytest.mark.parametrize("policy,left_count", [("show", 3), ("critical-only", 1), ("suppress", 0)])
def test_m09_x11_only_fullscreen_per_output_and_all_urgencies(tmp_path, monkeypatch, policy, left_count):
    async def run():
        with two_outputs(tmp_path, monkeypatch) as socket, X11() as x11:
            await asyncio.sleep(.06)
            left = map_x(x11, floating=True)
            i3_cmd("workspace 12", socket)
            right = map_x(x11)
            assert focused() == right and rectangle(left)[0] < 960 <= rectangle(right)[0]
            i3_path(None)
            env = environment(tmp_path, f'animation.enabled=false\nbehavior.fullscreen="{policy}"\n')
            async with clients() as (bus,), daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                for urgency in [0, 1, 2]:
                    await send(bus, f"A{urgency}", hints=located("left", urgency))
                    await send(bus, f"B{urgency}", hints=located("right", urgency))
                await let_status(bus, lambda s: s["visible_count"] == 6)
                assert focused() == right
                i3_cmd(f'[id="{left}"] fullscreen enable', socket)
                wait_for(lambda: "_NET_WM_STATE_FULLSCREEN" in tool("xprop", "-id", hex(left), "_NET_WM_STATE"))
                i3_cmd("workspace 12", socket)
                app_focus(right)
                await let_status(bus, lambda s: s["visible_count"] == left_count + 3)
                wait_for(lambda: mapped_sides().count("left") == left_count)
                assert mapped_sides().count("right") == 3
                tool("xdotool", "key", "x")
                assert wait_for(lambda: x11.typed(right))
                # A floating dialog and a maximized state never take over
                # evidence for the original fullscreen window.
                dialog = map_x(x11, x=1300, floating=True)
                tool("xprop", "-id", hex(dialog), "-f", "_NET_WM_STATE", "32a", "-set",
                     "_NET_WM_STATE", "_NET_WM_STATE_MAXIMIZED_VERT, _NET_WM_STATE_MAXIMIZED_HORZ")
                await let_status(bus, lambda s: s["visible_count"] == left_count + 3)
                i3_cmd(f'[id="{left}"] fullscreen disable', socket)
                wait_for(lambda: "_NET_WM_STATE_FULLSCREEN" not in tool("xprop", "-id", hex(left), "_NET_WM_STATE"))
                await let_status(bus, lambda s: s["visible_count"] == 6)
                assert not seen
    asyncio.run(run())


def test_m09_x11_spanning_hidden_and_output_removal(tmp_path, monkeypatch):
    async def run():
        with two_outputs(tmp_path, monkeypatch) as socket, X11() as x11:
            span = map_x(x11, floating=True)
            i3_cmd(f'[id="{span}"] resize set 1200 px 480 px; [id="{span}"] move position 300 px 100 px', socket)
            wait_for(lambda: rectangle(span)[0] < 960 < sum(rectangle(span)[::2]))
            i3_path(None)
            env = environment(tmp_path, 'animation.enabled=false\nbehavior.fullscreen="suppress"\n')
            async with clients() as (bus,), daemon(env, bus):
                first = await send(bus, "One", hints=located("left"))
                second = await send(bus, "Two", hints=located("right"))
                await let_status(bus, lambda s: s["visible_count"] == 2)
                x11_fullscreen(span, True)
                await let_status(bus, lambda s: s["waiting_count"] == 2)
                wait_for(lambda: not mapped_windows())
                i3_cmd("workspace 13", socket)
                await let_status(bus, lambda s: s["visible_count"] == 2)
                tool("xrandr", "--delmonitor", "fake-0")
                await let_status(bus, lambda s: s["visible_count"] == 2)
                wait_for(lambda: mapped_sides() == ["right", "right"])
                for id_ in (first, second):
                    assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []
    asyncio.run(run())


def test_m09_i3_group_local_global_and_reconnect(tmp_path, monkeypatch):
    async def run():
        with two_outputs(tmp_path, monkeypatch) as socket, X11() as x11:
            map_x(x11)  # Keep a sibling outside the fullscreen group.
            first = map_x(x11)
            i3_cmd("split v", socket)
            second = map_x(x11)
            tree = json.loads(tool("i3-msg", "-s", socket, "-t", "get_tree"))
            def nodes(root):
                yield root
                for child in root["nodes"] + root["floating_nodes"]:
                    yield from nodes(child)
            group, = [
                node for node in nodes(tree)
                if node["type"] == "con" and node["window"] is None
                and {child["window"] for child in node["nodes"]} == {first, second}
            ]
            selector = f'[con_id="{group["id"]}"]'
            i3_cmd(f"{selector} fullscreen enable", socket)
            for window in (first, second):
                assert "_NET_WM_STATE_FULLSCREEN" not in tool("xprop", "-id", hex(window), "_NET_WM_STATE")
            env = environment(tmp_path, 'animation.enabled=false\nbehavior.fullscreen="suppress"\n')
            async with clients() as (bus,), daemon(env, bus):
                await send(bus, "Local A", hints=located("left"))
                await send(bus, "Local B", hints=located("right"))
                await let_status(bus, lambda s: s["visible_count"] == 1 and s["waiting_count"] == 1)
                wait_for(lambda: mapped_sides() == ["right"])
                i3_cmd(f"{selector} fullscreen disable; {selector} fullscreen enable global", socket)
                await let_status(bus, lambda s: s["waiting_count"] == 2)
                wait_for(lambda: not mapped_windows())
                i3_cmd(f"{selector} fullscreen disable; {selector} fullscreen enable", socket)
                await let_status(bus, lambda s: s["visible_count"] == 1)
                i3_cmd("workspace 12", socket)
                external = map_x(x11, x=1320, floating=True)
                x11_fullscreen(external, True)
                await let_status(bus, lambda s: s["waiting_count"] == 2)
                i3_path(str(tmp_path / "disconnected-socket"))
                await let_status(bus, lambda s: s["visible_count"] == 1)
                wait_for(lambda: mapped_sides() == ["left"])
                i3_path(socket)
                await let_status(bus, lambda s: s["waiting_count"] == 2)
                x11_fullscreen(external, False)
                await let_status(bus, lambda s: s["visible_count"] == 1)
                i3_cmd(f"{selector} fullscreen disable", socket)
                await let_status(bus, lambda s: s["visible_count"] == 2)
    asyncio.run(run())


@pytest.mark.parametrize("lock_first", [False, True])
def test_m09_preserves_visible_budget_through_both_release_orders(tmp_path, monkeypatch, lock_first):
    async def run():
        with two_outputs(tmp_path, monkeypatch) as socket, X11() as x11:
            display = map_x(x11, floating=True)
            i3_cmd("workspace 12", socket)
            map_x(x11)
            i3_path(None)
            env = environment(tmp_path, "animation.enabled=false\n")
            async with clients(count=2) as (bus, controls), daemon(env, bus):
                timed = await send(bus, "Five visible seconds", timeout=-1, hints=located("left"))
                await let_status(bus, lambda s: s["visible_count"] == 1)
                await asyncio.sleep(2)
                x11_fullscreen(display, True)
                await let_status(bus, lambda s: s["waiting_count"] == 1)
                await acquire(controls, "PRIVATE-timing")
                for side in ("left", "right"):
                    await send(bus, "Ordinary held", hints=located(side))
                    await send(bus, "Critical held", hints=located(side, 2))
                await let_status(bus, lambda s: s["locked"] and s["waiting_count"] == 5)
                if lock_first:
                    await release(controls, "PRIVATE-timing")
                    await let_status(bus, lambda s: s["visible_count"] == 3 and s["waiting_count"] == 2)
                    assert mapped_sides().count("right") == 2
                    await asyncio.sleep(.3)
                    x11_fullscreen(display, False)
                else:
                    x11_fullscreen(display, False)
                    await asyncio.sleep(.25)
                    assert not mapped_windows()
                    await release(controls, "PRIVATE-timing")
                _, _ = await let_status(bus, lambda s: s["visible_count"] == 5)
                started = time.monotonic()
                await let_status(bus, lambda s: s["retained_count"] == 1 and s["visible_count"] == 4)
                assert 2.45 < time.monotonic() - started < 3.55
                assert await send(bus, "Still live", replaces=timed, hints=located("left")) == timed
    asyncio.run(run())


def test_m09_manual_holds_survive_callers_and_enforce_exact_release(tmp_path):
    async def run():
        env = environment(tmp_path, 'animation.enabled=false\n')
        async with clients(count=2) as (bus, other), daemon(env, bus) as (_, unique):
            seen = listen(bus, unique)
            generated = await ctl("lock", env=env)
            assert generated[0] == 0 and not generated[2]
            first = generated[1].decode().strip()
            assert re.fullmatch(r"[a-f0-9]{32}", first)
            held = "PRIVATE-opaque-λ"
            async with clients() as (short_lived,):
                await acquire(short_lived, held)
            assert await state(other, first) == await state(other, held) == "active"
            denied(await control(other, "LockWithId", "s", held), ERR + "InvalidArgs")
            denied(await control(other, "LockWithId", "s", "bad\nvalue"), ERR + "InvalidArgs")
            denied(await control(other, "Unlock", "s", held + " "), ERR + "AccessDenied")
            assert await state(other, held + " ") == "absent"
            one = await send(bus, "Critical", hints={"urgency": Variant("y", 2)})
            two = await send(bus, "Replace me")
            three = await send(bus, "Close me")
            assert await send(bus, "Revised", replaces=two) == two
            assert result(await exchange(bus, "CloseNotification", "u", [three])) == []
            await wait_signals(seen, 1)
            assert seen[0][2] == [three, 3]
            await let_status(bus, lambda s: s["locked"] and s["waiting_count"] == 2)
            assert not mapped_windows()
            denied(await control(other, "OpenPending"), CONTROL + ".Error.Locked")
            assert await ctl("unlock", "--json", env=env, value=(held + "\n").encode()) == (
                0, b'{"ok":true,"result":null}\n', b"")
            await let_status(bus, lambda s: s["locked"])
            assert await state(other, held) == "absent"
            assert await ctl("unlock", env=env, value=first.encode()) == (0, b"", b"")
            await let_status(bus, lambda s: not s["locked"] and s["visible_count"] == 2)
            assert not named("Grelot Pending") and not named("Grelot keyboard")
            assert result(await exchange(bus, "CloseNotification", "u", [one])) == []
    asyncio.run(run())


def test_m09_ui_ack_is_required_before_active_hold_and_under_load(tmp_path):
    async def run():
        env = environment(tmp_path, 'animation.enabled=false\n')
        async with clients(count=2) as (bus, controls), daemon(env, bus):
            live = await send(bus, "Menu", "Text", actions=("default", "Body", "other", "Other"))
            await let_status(bus, lambda s: s["visible_count"] == 1)
            assert result(await control(controls, "Focus", "a{sv}", target(live))) == []
            window, = wait_for(lambda: named("Grelot keyboard"))
            tool("xdotool", "keydown", "Return")
            assert result(await control(controls, "OpenPending")) == []
            wait_for(lambda: named("Grelot Pending"))
            with X11() as display:
                display.grab()
                try:
                    pending = asyncio.create_task(control(controls, "LockWithId", "s", "PRIVATE-ui"))
                    await let_status(bus, lambda s: s["locked"])
                    assert not pending.done() and await state(bus, "PRIVATE-ui") == "pending"
                    for i in range(25):
                        assert await send(bus, f"Still processing {i}", replaces=live) == live
                    assert await state(bus, "PRIVATE-ui") == "pending"
                finally:
                    display.ungrab()
                    tool("xdotool", "keyup", "Return")
            assert result(await pending) == ["PRIVATE-ui"]
            assert await state(bus, "PRIVATE-ui") == "active"
            assert not mapped_windows()
            assert not named("Grelot Pending") and not named("Grelot keyboard")
            await release(controls, "PRIVATE-ui")
            await let_status(bus, lambda s: s["visible_count"] == 1)
            assert not named("Grelot Pending") and not named("Grelot keyboard")
            assert not named("Grelot capacity")
    asyncio.run(run())


def test_m09_audio_ack_follows_stream_confirmation(tmp_path, monkeypatch):
    async def run():
        with audio_server("pulseaudio", monkeypatch, tmp_path / "pulse") as audio:
            wav = synth_wav(tmp_path / "seconds.wav", seconds=4.5)
            env = environment(tmp_path, 'sound.mode="sender"\nanimation.enabled=false\n')
            async with clients(count=2) as (bus, controls), daemon(env, bus):
                # Allow discovery of the explicitly selected null sink.
                await asyncio.sleep(.35)
                sound = {"sound-file": Variant("s", str(wav))}
                await send(bus, "Already playing", hints=sound)
                wait_for(lambda: tool("pactl", "list", "short", "sink-inputs"))
                audio.send_signal(signal.SIGSTOP)
                try:
                    waiting = asyncio.create_task(control(controls, "LockWithId", "s", "PRIVATE-audio"))
                    await let_status(bus, lambda s: s["locked"])
                    wait_for(lambda: not mapped_windows())
                    assert await state(bus, "PRIVATE-audio") == "pending"
                    assert not waiting.done()
                    await send(bus, "Critical with sound", hints=sound | {"urgency": Variant("y", 2)})
                    await asyncio.sleep(.18)
                    assert not waiting.done()
                finally:
                    audio.send_signal(signal.SIGCONT)
                assert result(await waiting) == ["PRIVATE-audio"]
                wait_for(lambda: not tool("pactl", "list", "short", "sink-inputs"))
                await release(controls, "PRIVATE-audio")
                await let_status(bus, lambda s: s["visible_count"] == 2)
                await asyncio.sleep(.25)
                assert not tool("pactl", "list", "short", "sink-inputs")
    asyncio.run(run())


class LoginSession(ServiceInterface):
    def __init__(self, path, display, locked, uid=None):
        super().__init__(SESSION)
        self.path = path
        self.display = display
        self.locked = locked
        self.uid = os.getuid() if uid is None else uid

    @dbus_property(access=PropertyAccess.READ)
    def User(self) -> "(uo)":
        return [self.uid, ROOT + "/user/example"]

    @dbus_property(access=PropertyAccess.READ)
    def Display(self) -> "s":
        return self.display

    @dbus_property(access=PropertyAccess.READ)
    def Type(self) -> "s":
        return "x11"

    @dbus_property(access=PropertyAccess.READ)
    def Class(self) -> "s":
        return "user"

    @dbus_property(access=PropertyAccess.READ)
    def Remote(self) -> "b":
        return False

    @dbus_property(access=PropertyAccess.READ)
    def State(self) -> "s":
        return "active"

    @dbus_property(access=PropertyAccess.READ)
    def LockedHint(self) -> "b":
        return self.locked

    @dbus_signal()
    def Lock(self) -> "":
        return None

    @dbus_signal()
    def Unlock(self) -> "":
        return None

    def change(self, value):
        self.locked = value
        self.emit_properties_changed({"LockedHint": value})


class LoginManager(ServiceInterface):
    def __init__(self, sessions, pid_path):
        super().__init__(MANAGER)
        self.sessions = sessions
        self.pid_path = pid_path

    @method()
    def GetSessionByPID(self, pid: "u") -> "o":
        return self.pid_path

    @method()
    def ListSessions(self) -> "a(susso)":
        return [[item.path.rsplit("/", 1)[1], item.uid, "synthetic", "seat0", item.path]
                for item in self.sessions]

    @dbus_signal()
    def SessionRemoved(self, id_: "s", path: "o") -> "so":
        return [id_, path]


async def provide(bus, manager):
    bus.export(ROOT, manager)
    for session in manager.sessions:
        bus.export(session.path, session)
    await bus.request_name(LOGIN, NameFlag.DO_NOT_QUEUE)


@pytest.mark.parametrize("ambiguous", [False, True])
def test_m09_logind_initial_identity_and_provider_restart(tmp_path, ambiguous):
    async def run():
        env = environment(tmp_path, 'animation.enabled=false\n')
        display = env["DISPLAY"]
        with private_bus(tmp_path, env) as (_, address):
            env["DBUS_SYSTEM_BUS_ADDRESS"] = address
            async with clients(address, count=2) as (provider, replacement), clients() as (bus,):
                correct = LoginSession(ROOT + "/session/right", display, True)
                wrong = LoginSession(ROOT + "/session/wrong", ":654", False)
                twin = LoginSession(ROOT + "/session/twin", display, False)
                sessions = [wrong, correct, twin] if ambiguous else [wrong, correct]
                manager = LoginManager(sessions, wrong.path)
                await provide(provider, manager)
                async with daemon(env, bus):
                    _, first = await let_status(bus, lambda s: True)
                    assert first["locked"] is not ambiguous
                    await send(bus, "Arrives after initial state")
                    if ambiguous:
                        await let_status(bus, lambda s: s["visible_count"] == 1)
                        sessions.remove(twin)
                        manager.SessionRemoved("twin", twin.path)
                    await let_status(bus, lambda s: s["locked"] and s["waiting_count"] == 1)
                    assert not mapped_windows()
                    correct.Unlock()
                    wrong.change(False)
                    await asyncio.sleep(.3)
                    await let_status(bus, lambda s: s["locked"])
                    await acquire(bus, "PRIVATE-manual")
                    correct.Lock()
                    correct.Lock()
                    await provider.release_name(LOGIN)
                    await asyncio.sleep(.22)
                    await release(bus, "PRIVATE-manual")
                    await let_status(bus, lambda s: s["locked"])
                    new_wrong = LoginSession(wrong.path, ":654", False, uid=os.getuid() + 1)
                    await provide(replacement, LoginManager([new_wrong], new_wrong.path))
                    await asyncio.sleep(.32)
                    await let_status(bus, lambda s: s["locked"])
                    await replacement.release_name(LOGIN)
                    replacement.unexport(ROOT)
                    replacement.unexport(new_wrong.path)
                    clear = LoginSession(correct.path, display, False)
                    await provide(replacement, LoginManager([clear], clear.path))
                    await let_status(bus, lambda s: not s["locked"] and s["visible_count"] == 1)
                    clear.Lock()
                    await let_status(bus, lambda s: s["locked"])
                    clear.change(True)
                    clear.Unlock()
                    await let_status(bus, lambda s: s["locked"])
                    clear.change(False)
                    await let_status(bus, lambda s: not s["locked"] and s["visible_count"] == 1)
    asyncio.run(run())


def test_m09_private_unlock_framing_and_no_invalid_dispatch(tmp_path):
    async def run():
        env = environment(tmp_path, "")
        async with clients() as (bus,), daemon(env, bus):
            hold = "PRIVATE-input"
            await acquire(bus, hold)
            for value in (b"", b"\xff", b"PRIVATE-input\n\n", b"PRIVATE-input\0", b"PRIVATE-input\r\n",
                          b"PRIVATE-input\nsecond", b"A" * 1025):
                rc, out, err = await ctl("unlock", "--json", env=env, value=value)
                assert (rc, out) == (2, b"")
                assert b"PRIVATE" not in err
                assert json.loads(err)["error"]["category"] == "invalid_arguments"
            assert (await ctl("unlock", hold, env=env))[0] == 2
            master, slave = pty.openpty()
            try:
                local = await asyncio.to_thread(sp.run, [BIN / "grelotctl", "unlock"],
                                                env=env, stdin=slave, capture_output=True, timeout=3)
                assert local.returncode == 2 and not local.stdout
            finally:
                os.close(master)
                os.close(slave)
            directory = os.open(tmp_path, os.O_RDONLY)
            try:
                local = await asyncio.to_thread(sp.run, [BIN / "grelotctl", "unlock", "--json"],
                                                env=env, stdin=directory, capture_output=True, timeout=3)
                assert local.returncode == 1 and not local.stdout
            finally:
                os.close(directory)
            proc = await asyncio.create_subprocess_exec(BIN / "grelotctl", "unlock",
                env=env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
            try:
                proc.stdin.write(hold.encode())
                await proc.stdin.drain()
                assert await asyncio.wait_for(proc.wait(), 3) == 2
                assert b"PRIVATE" not in (await proc.stderr.read())
            finally:
                proc.stdin.close()
                if proc.returncode is None:
                    proc.kill()
                    await proc.wait()
            assert await state(bus, hold) == "active"
            assert (await ctl("unlock", value=b"wrong-id", env=env))[0] == 5
            assert await ctl("unlock", value=hold.encode(), env=env) == (0, b"", b"")
            await acquire(bus, hold)
            assert await ctl("unlock", value=hold.encode() + b"\n", env=env) == (0, b"", b"")
    asyncio.run(run())



def locker_fixture(tmp_path, env, token, *, code=0):
    bin_ = tmp_path / "locker-bin"
    bin_.mkdir(exist_ok=True)
    file = bin_ / "i3lock"
    file.write_text("""#!/usr/bin/env python3
import os, time, sys
from pathlib import Path
assert sys.argv[1:] == ["--nofork"]
started = Path(os.environ["LOCKER_FIXTURE"])
started.touch()
deadline = time.monotonic() + 8
while not started.with_suffix(".return").exists() and time.monotonic() < deadline:
    time.sleep(.02)
sys.exit(int(os.environ["LOCKER_RC"]))
""")
    file.chmod(0o700)
    started = tmp_path / token
    child = env | {
        "PATH": str(bin_) + os.pathsep + env["PATH"],
        "LOCKER_FIXTURE": str(started),
        "LOCKER_RC": str(code),
    }
    return child, started


async def wrapper(env):
    return await asyncio.create_subprocess_exec(
        Path("support/i3/grelot-lock.py").resolve(), env=env, stdout=sp.PIPE, stderr=sp.PIPE
    )


async def locker_started(marker):
    async def seen():
        return marker.exists()
    await until(seen)


async def finish_locker(process, marker, expected):
    marker.with_suffix(".return").touch()
    out, err = await asyncio.wait_for(process.communicate(), 4)
    assert process.returncode == expected and not out and b"PRIVATE" not in err
    return err


def test_m09_wrapper_concurrent_pending_holds_and_release(tmp_path):
    async def run():
        env = environment(tmp_path, "animation.enabled=false\n")
        a_env, a = locker_fixture(tmp_path, env, "locker-a")
        b_env, b = locker_fixture(tmp_path, env, "locker-b")
        async with clients() as (bus,), daemon(env, bus):
            await send(bus, "Visible before wrappers")
            await let_status(bus, lambda s: s["visible_count"] == 1)
            with X11() as display:
                display.grab()
                try:
                    first, second = await asyncio.gather(wrapper(a_env), wrapper(b_env))
                    await asyncio.gather(locker_started(a), locker_started(b))
                    await let_status(bus, lambda s: s["locked"])
                    assert first.returncode is None and second.returncode is None
                finally:
                    display.ungrab()
            # Allow the real UI confirmation to finish before either locker returns.
            wait_for(lambda: not mapped_windows())
            assert b"unconfirmed" in (await finish_locker(first, a, 0))
            await let_status(bus, lambda s: s["locked"])
            assert not mapped_windows()
            assert b"unconfirmed" in (await finish_locker(second, b, 0))
            await let_status(bus, lambda s: not s["locked"] and s["visible_count"] == 1)
    asyncio.run(run())


def test_m09_wrapper_unavailable_cancelled_and_replacement_owner(tmp_path):
    async def run():
        env = environment(tmp_path, "animation.enabled=false\n")
        with private_bus(tmp_path, env) as (_, address):
            env["DBUS_SESSION_BUS_ADDRESS"] = address
            async with clients(address) as (bus,):
                missing, marker = locker_fixture(tmp_path, env, "no-service")
                child = await wrapper(missing)
                await locker_started(marker)
                assert b"unconfirmed" in (await finish_locker(child, marker, 0))
                cancelled, marker = locker_fixture(tmp_path, env, "failed-locker", code=1)
                async with daemon(env, bus):
                    child = await wrapper(cancelled)
                    await locker_started(marker)
                    assert b"successful unlock" in (await finish_locker(child, marker, 1))
                    await let_status(bus, lambda s: s["locked"])
                restarting, marker = locker_fixture(tmp_path, env, "owner-restart")
                async with daemon(env, bus):
                    child = await wrapper(restarting)
                    await locker_started(marker)
                    await let_status(bus, lambda s: s["locked"])
                async with daemon(env, bus):
                    await acquire(bus, "PRIVATE-new-daemon")
                    assert b"Could not confirm release" in (await finish_locker(child, marker, 0))
                    assert await state(bus, "PRIVATE-new-daemon") == "active"
                    await release(bus, "PRIVATE-new-daemon")
    asyncio.run(run())


def test_m09_cli_mutations_lost_reply_is_unknown_and_never_replayed(tmp_path):
    async def run():
        env = environment(tmp_path)
        with private_bus(tmp_path, env) as (_, address):
            env["DBUS_SESSION_BUS_ADDRESS"] = address
            async with clients(address) as (endpoint,):
                await endpoint.request_name(CONTROL, NameFlag.DO_NOT_QUEUE)
                await endpoint.request_name("org.freedesktop.Notifications", NameFlag.DO_NOT_QUEUE)
                calls = []
                released = []
                def discard_reply(message):
                    if message.interface != CONTROL:
                        return None
                    if message.member == "Lock":
                        calls.append("Lock")
                        return True
                    if message.member == "Unlock":
                        calls.append("Unlock")
                        released.append(message.body[0])
                        return True
                    return None
                endpoint.add_message_handler(discard_reply)
                locked, unlocked = await asyncio.gather(
                    ctl("lock", "--json", env=env, timeout=8),
                    ctl("unlock", "--json", env=env, value=b"PRIVATE-lost\n", timeout=8),
                )
                assert calls.count("Lock") == calls.count("Unlock") == 1
                assert released == ["PRIVATE-lost"]
                for rc, out, err in (locked, unlocked):
                    assert (rc, out) == (9, b"")
                    assert b"PRIVATE" not in err
                    assert json.loads(err)["error"]["category"] == "outcome_unknown"
    asyncio.run(run())


def test_m09_fullscreen_stops_only_affected_audio(tmp_path, monkeypatch):
    async def run():
        with two_outputs(tmp_path, monkeypatch) as socket, X11() as display, \
             audio_server("pulseaudio", monkeypatch, tmp_path / "audio"):
            fullscreen = map_x(display, floating=True)
            i3_cmd("workspace 12", socket)
            map_x(display)
            i3_path(None)
            wav = synth_wav(tmp_path / "synthetic.wav", seconds=4.5)
            env = environment(tmp_path, 'animation.enabled=false\nbehavior.fullscreen="suppress"\n')
            async with clients() as (bus,), daemon(env, bus):
                await asyncio.sleep(.35)
                sound = {"sound-file": Variant("s", str(wav))}
                await send(bus, "Left audio", hints=located("left") | sound)
                left, = wait_for(lambda: tool("pactl", "list", "short", "sink-inputs").splitlines())
                await send(bus, "Right audio", hints=located("right") | sound)
                two = wait_for(lambda: entries if len(entries := tool("pactl", "list", "short", "sink-inputs").splitlines()) == 2 else None)
                right, = set(entries.split()[0] for entries in two) - {left.split()[0]}
                x11_fullscreen(fullscreen, True)
                await let_status(bus, lambda s: s["visible_count"] == 1 and s["waiting_count"] == 1)
                def surviving_streams():
                    lines = tool("pactl", "list", "short", "sink-inputs").splitlines()
                    return [line.split()[0] for line in lines] == [right]
                wait_for(surviving_streams)
                x11_fullscreen(fullscreen, False)
                await let_status(bus, lambda s: s["visible_count"] == 2)
                assert surviving_streams()
    asyncio.run(run())


def test_m09_lock_cancels_prompts_keys_and_capacity_without_exit_animation(tmp_path):
    async def run():
        # Keep the link under the pointer while clicking. Lock must still bypass the exit fade.
        env, opened = handler_environment(tmp_path, """
animation.appear="none"
animation.dismiss="fade"
animation.dismiss_duration_ms=1000
links.confirmation="always"
limits.max_notifications=2
limits.reserved_critical_notifications=0
""")
        async with clients(count=2) as (bus, controls), daemon(env, bus) as (_, unique):
            seen = listen(bus, unique)
            live = await send(bus, body='<a href="https://example.test/fixture">Link</a>')
            window, = wait_for(mapped_windows)
            height = rectangle(window)[3]
            click(window, 30, 53)
            grown = wait_for(lambda: rectangle(window)[3] if rectangle(window)[3] > height else 0)
            await send(bus, "In progress", hints={"urgency": Variant("y", 2)})
            denied(await exchange(bus, "Notify", "susssasa{sv}i",
                ["Fixture", 0, "", "Capacity", "", [], {}, 0]), ERR + "LimitsExceeded")
            wait_for(lambda: named("Grelot capacity"))
            move(window, 65, grown - 33)
            tool("xdotool", "mousedown", "1")
            try:
                await acquire(controls, "PRIVATE-prompt")
                assert not mapped_windows() and not named("Grelot capacity")
            finally:
                tool("xdotool", "mouseup", "1")
            await release(controls, "PRIVATE-prompt")
            await let_status(bus, lambda s: s["visible_count"] == 2)
            assert not opened.exists() and not seen
            focus = result(await control(controls, "Focus", "a{sv}", target(live)))
            assert focus == []
            wait_for(lambda: named("Grelot keyboard"))
            tool("xdotool", "keydown", "Return")
            try:
                await acquire(controls, "PRIVATE-key")
                assert not named("Grelot keyboard") and not mapped_windows()
            finally:
                tool("xdotool", "keyup", "Return")
            await release(controls, "PRIVATE-key")
            await let_status(bus, lambda s: s["visible_count"] == 2)
            assert not opened.exists() and not seen
            assert not named("Grelot keyboard") and not named("Grelot Pending")
            assert await send(bus, "Menu fixture", replaces=live,
                              actions=("first", "First", "second", "Second", "third", "Third", "fourth", "Fourth")) == live
            await let_status(bus, lambda s: s["visible_count"] == 2)
            assert result(await control(controls, "ShowActions", "a{sv}", target(live))) == []
            wait_for(lambda: named("Grelot keyboard"))
            await acquire(controls, "PRIVATE-menu")
            assert not mapped_windows() and not named("Grelot keyboard") and not seen

    asyncio.run(run())
