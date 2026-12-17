"""M10 checks the daemon, file monitor, and control clients independently."""
import asyncio
import json
import os
from pathlib import Path
import tempfile
import time
import tomllib

from dbus_next import Variant
import pytest

from conftest import wait_for
from test_audio import audio_server
from test_control_runtime import control, ctl, denied, let_status, named, result, target
from test_delivery import BIN, CONTROL, ERR, X11, clients, daemon, environment, exchange, mapped_windows, owner, private_bus, until
from test_media import colors, png, synth_wav, tool, variant
from test_presentation import click, handler_environment, listen, move, rectangle, send, wait_signals
from test_storage_runtime import committed, db, rows
from test_suppression import ROOT, LoginManager, LoginSession, acquire, located, map_x, provide, release, two_outputs, x11_fullscreen


COMMON = "animation.enabled=false\n"
ICON = "behavior.icon_mode"
CAPABILITIES = {
    "actions", "action-icons", "body", "body-markup", "body-hyperlinks", "body-images",
    "persistence", "sound",
}


def config_file(env):
    return Path(env["XDG_CONFIG_HOME"]) / "grelot/config.toml"


def replace(path, text):
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as copy:
        copy.write(text)
    os.replace(copy.name, path)


def properties(reply):
    revision, values = result(reply)
    return revision, {key: value.value for key, value in values.items()}


def restart_requested(status, expected):
    pending = status["restart_pending"]
    return (not pending) if expected is None else (
        list(pending) == [ICON] and tuple(value.value for value in pending[ICON]) == ("multi", expected)
    )


async def reload(bus):
    applied, restart = result(await control(bus, "Reload"))
    return applied, {key: [part.value for part in value] for key, value in restart.items()}


async def snapshot(bus):
    return properties(await control(bus, "GetStatus"))


async def caps(bus, expected):
    (reported,) = result(await exchange(bus, "GetCapabilities"))
    assert set(reported) == CAPABILITIES | {expected}
    assert len(reported) == 9
    info = result(await exchange(bus, "GetServerInformation"))
    assert len(info) == 4 and info[0] == "Grelot" and all(info)
    assert info[3] == "1.3"


def setting_values(kind, current):
    if ":" in kind:
        lower, upper = kind.split(":")
        candidate = int(lower) if current != int(lower) else int(lower) + 1
        if upper and candidate > int(upper):
            candidate = int(upper) - 1
        return candidate, int(lower) - 1, False
    if "," in kind:
        return next(v for v in kind.split(",") if v != current), "invalid-value", False
    good, bound, wrong_type = {
        "bool": (not current, None, 1),
        "volume": (0.25, 1.01, False),
        "color": ("#b12ace", "red", False),
        "font": ("Sans 14", "Sans 73", False),
        "event": ("bell", "/tmp/file", False),
        "sound-path": ("sounds/tone.wav", "../tone.wav", False),
        "output": ("primary", "", False),
        "schemes": (["https"], ["file"], False),
        "keys": ([], [""], False),
    }[kind]
    return good, bound, wrong_type


def test_m10_all_setting_paths_validated_and_reported_by_running_daemon(tmp_path):
    async def run():
        fixtures = Path(__file__).with_name("fixtures")
        default_text = (fixtures / "defaults.toml").read_text()
        defaults = tomllib.loads(default_text)
        env = environment(tmp_path)
        env["XDG_STATE_HOME"] = str(tmp_path / "state")
        path = config_file(env)
        path.unlink()
        async with clients() as (bus,), daemon(env, bus) as (_, unique):
            path.write_text(default_text)
            assert await reload(bus) == ([], {})
            checked = []
            for line in (fixtures / "settings.txt").read_text().splitlines():
                key, when, kind = line.split()
                current = defaults
                for part in key.split("."):
                    current = current.get(part, {}) if isinstance(current, dict) else {}
                # These lower bounds require the companion setting to
                # preserve the frozen cross-setting constraints.
                extra = {
                    "layout.max_width": "layout.min_width=200\n",
                    "limits.max_notifications": "limits.reserved_critical_notifications=0\n",
                    "limits.max_payload_memory_mib": "limits.reserved_critical_memory_mib=0\n",
                }.get(key, "")
                value, bound, wrong_type = setting_values(kind, current)
                path.write_text(extra + f"{key}={json.dumps(value)}\n")
                applied, pending = await reload(bus)
                if when == "Restart":
                    assert key not in applied and pending == {key: ["multi", "static"]}
                else:
                    assert key in applied and not pending, (key, applied)
                revision, before = await snapshot(bus)
                for invalid in [wrong_type] + ([] if bound is None else [bound]):
                    path.write_text(extra + f"{key}={json.dumps(invalid)}\n")
                    denied(await control(bus, "Reload"), CONTROL + ".Error.InvalidConfig")
                    assert await snapshot(bus) == (revision, before), key
                path.write_text(default_text)
                _, reset = await reload(bus)
                assert not reset
                checked.append(key)
            assert len(set(checked)) == 110
            print(f"M10 running daemon accepted and validated {len(checked)} setting paths")
            assert await owner(bus) == unique
    asyncio.run(run())


def test_m10_manual_atomic_restart_notice_and_actual_capabilities(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON)
        path = config_file(env)
        async with clients() as (bus,):
            async with daemon(env, bus) as (_, unique):
                await caps(bus, "icon-multi")
                id_ = await send(bus, "Running profile", hints={"value": Variant("i", 25)})
                await let_status(bus, lambda s: s["visible_count"] == 1)
                window, = wait_for(mapped_windows)
                replace(path, COMMON + 'config.auto_reload=false\ntheme.background="#b221df"\nbehavior.icon_mode="static"\n')
                applied, pending = await reload(bus)
                assert {"config.auto_reload", "theme.background"} <= set(applied)
                assert ICON not in applied and pending == {ICON: ["multi", "static"]}
                await caps(bus, "icon-multi")
                with X11() as display:
                    wait_for(lambda: window in mapped_windows() and colors(display, window)[0xb221df] > 100)
                rc, out, err = await ctl("status", "--json", env=env)
                assert (rc, err) == (0, b"")
                assert json.loads(out)["result"]["snapshot"]["restart_pending"] == {
                    ICON: {"active": "multi", "requested": "static"}
                }

                # Mixed invalid changes never clear pending restart information.
                path.write_text(COMMON + 'config.auto_reload=false\ntheme.background="#112244"\n'
                                'behavior.icon_mode="multi"\nlayout.margin=-4\n')
                denied(await control(bus, "Reload"), CONTROL + ".Error.InvalidConfig")
                assert (await ctl("reload", "--json", env=env))[0] == 8
                _, snap = await snapshot(bus)
                assert restart_requested(snap, "static") and snap["visible_count"] == 1
                assert await owner(bus) == unique and mapped_windows() == [window]
                with X11() as display:
                    assert colors(display, window)[0xb221df] > 100

                path.write_text(COMMON + 'config.auto_reload=false\ntheme.background="#b221df"\n')
                rc, out, err = await ctl("reload", "--json", env=env)
                assert (rc, err) == (0, b"")
                assert json.loads(out)["result"] == {"applied": [], "restart_pending": {}}
                await let_status(bus, lambda s: restart_requested(s, None))
                assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []
                path.write_text(COMMON + 'config.auto_reload=false\nbehavior.icon_mode="static"\n')
                assert await reload(bus) == (["theme.background", "theme.urgency.critical.background",
                                             "theme.urgency.low.background", "theme.urgency.normal.background"],
                                             {ICON: ["multi", "static"]})
                assert await owner(bus) == unique
            async with daemon(env, bus):
                await caps(bus, "icon-static")
                assert restart_requested((await snapshot(bus))[1], None)
    asyncio.run(run())


def test_m10_watcher_trailing_debounce_atomic_save_and_manual_when_disabled(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON)
        path = config_file(env)
        async with clients() as (bus,), daemon(env, bus) as (_, unique):
            await let_status(bus, lambda s: restart_requested(s, None))
            id_ = await send(bus, "Automatic theme")
            window, = wait_for(mapped_windows)
            replace(path, COMMON + 'behavior.icon_mode="static"\n')
            await asyncio.sleep(.065)
            path.write_text(COMMON + 'behavior.icon_mode="multi"\n')
            await asyncio.sleep(.065)
            end = time.monotonic()
            themed = COMMON + 'theme.background="#b221df"\n'
            replace(path, themed + 'behavior.icon_mode="static"\n')
            await asyncio.sleep(.145)
            assert restart_requested((await snapshot(bus))[1], None)
            await let_status(bus, lambda s: restart_requested(s, "static"))
            elapsed = time.monotonic() - end
            assert .225 <= elapsed < 3
            print(f"M10 automatic reload after final atomic save: {elapsed * 1000:.0f} ms")
            with X11() as display:
                wait_for(lambda: window in mapped_windows() and colors(display, window)[0xb221df] > 100)
                revision, original = await snapshot(bus)
                replace(path, COMMON + 'theme.background="#542164"\nlayout.width=0\n')
                await asyncio.sleep(.40)
                assert await snapshot(bus) == (revision, original)
                assert colors(display, window)[0xb221df] > 100
                replace(path, themed)
                await let_status(bus, lambda s: restart_requested(s, None))
                assert colors(display, window)[0xb221df] > 100
            assert await owner(bus) == unique and mapped_windows() == [window]
            await caps(bus, "icon-multi")
            assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []

            path.write_text(themed + 'config.auto_reload=false\n')
            assert await reload(bus) == (["config.auto_reload"], {})
            rev, _ = await snapshot(bus)
            path.with_name("unrelated").write_text("ordinary unrelated input")
            replace(path, themed + 'config.auto_reload=false\nbehavior.icon_mode="static"\n')
            await asyncio.sleep(.36)
            revision, status = await snapshot(bus)
            assert revision == rev and restart_requested(status, None)
            assert await reload(bus) == ([], {ICON: ["multi", "static"]})

            path.write_text(themed + 'config.reload_debounce_ms=0\n')
            changed, pending = await reload(bus)
            assert changed == ["config.auto_reload", "config.reload_debounce_ms"] and not pending
            replace(path, themed + 'config.reload_debounce_ms=0\nbehavior.icon_mode="static"\n')
            await let_status(bus, lambda s: restart_requested(s, "static"))
    asyncio.run(run())


def test_m10_watch_missing_ancestors_and_replacement_with_failure_recovery(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON)
        root = tmp_path / "new" / "parents" / "xdg"
        env["XDG_CONFIG_HOME"] = str(root)
        path = config_file(env)
        async with clients() as (bus,), daemon(env, bus) as (_, unique):
            await caps(bus, "icon-multi")
            path.parent.mkdir(parents=True)
            replace(path, COMMON + 'behavior.icon_mode="static"\n')
            await let_status(bus, lambda s: restart_requested(s, "static"))
            id_ = await send(bus, "Retained on failure")
            await let_status(bus, lambda s: s["visible_count"] == 1)
            assert result(await control(bus, "Focus", "a{sv}", target(id_))) == []
            panel, = wait_for(lambda: named("Grelot keyboard"))

            path.unlink()
            denied(await control(bus, "Reload"), CONTROL + ".Error.InvalidConfig")
            path.write_text(COMMON + 'behavior.icon_mode="multi"\n')
            path.chmod(0)
            denied(await control(bus, "Reload"), CONTROL + ".Error.InvalidConfig")
            assert restart_requested((await snapshot(bus))[1], "static")
            assert named("Grelot keyboard") == [panel] and await owner(bus) == unique
            path.chmod(0o600)
            await let_status(bus, lambda s: restart_requested(s, None))

            removed = root.with_name("replaced-directory")
            root.rename(removed)
            path.parent.mkdir(parents=True)
            replace(path, COMMON + 'behavior.icon_mode="static"\n')
            await let_status(bus, lambda s: restart_requested(s, "static"))
            # A write to the detached tree must not retarget the running daemon.
            (removed / "grelot/config.toml").write_text(COMMON)
            await asyncio.sleep(.33)
            assert restart_requested((await snapshot(bus))[1], "static")
            path.write_text(COMMON)
            await let_status(bus, lambda s: restart_requested(s, None))
            assert named("Grelot keyboard") == [panel] and await owner(bus) == unique
            assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []
    asyncio.run(run())


def test_m10_manual_and_automatic_overlap_preserves_replies_and_latest_file(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON + 'config.reload_debounce_ms=0\n')
        path = config_file(env)
        async with clients(count=2) as (bus, other), daemon(env, bus):
            # An atomic put of a deliberately slow, but valid, parse.
            replace(path, "# overlapping synthetic comments\n" * 150_000
                    + COMMON + 'config.reload_debounce_ms=0\nbehavior.icon_mode="static"\n')
            await asyncio.sleep(.015)
            first = asyncio.create_task(reload(bus))
            replace(path, COMMON + 'config.reload_debounce_ms=0\nlayout.width=350\n')
            second = asyncio.create_task(reload(other))
            for applied, pending in await asyncio.gather(first, second):
                assert set(applied) <= {"layout.width"}
                assert set(pending) <= {ICON}
            await let_status(bus, lambda s: restart_requested(s, None))
            id_ = await send(bus, "Latest valid configuration")
            await let_status(bus, lambda s: s["visible_count"] == 1)
            window, = wait_for(mapped_windows)
            assert rectangle(window)[2] == 350
            assert await reload(bus) == ([], {})
            assert await reload(other) == ([], {})
            assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []
    asyncio.run(run())


def test_m10_live_reflow_stays_on_output_and_next_send_selects_new_route(tmp_path, monkeypatch):
    async def run():
        with two_outputs(tmp_path, monkeypatch):
            env = environment(tmp_path, COMMON + "config.auto_reload=false\nbehavior.max_visible=2\n")
            path = config_file(env)
            async with clients() as (bus,), daemon(env, bus) as (_, unique):
                left = [await send(bus, "Left", body="A long body\n" * 10, hints=located("left"))
                        for _ in range(3)]
                right = [await send(bus, "Right", hints=located("right")) for _ in range(3)]
                await let_status(bus, lambda s: s["visible_count"] == 4 and s["waiting_count"] == 2)
                assert result(await control(bus, "Focus", "a{sv}", target(left[0], "fake-0"))) == []
                panel, = wait_for(lambda: named("Grelot keyboard"))
                old_windows = mapped_windows()
                path.write_text(COMMON + """config.auto_reload=false
layout.output="fake-1"
layout.position="bottom-left"
layout.width=350
layout.padding=20
layout.icon_size=48
layout.max_visible_actions=5
progress.height=12
behavior.max_visible=1
behavior.default_timeout_ms=900
compatibility.stack_tags=false
keyboard.activate=["a"]
theme.background="#412468"
""")
                applied, pending = await reload(bus)
                assert "layout.output" in applied and "behavior.max_visible" in applied and not pending
                await let_status(bus, lambda s: s["visible_count"] == 2 and s["waiting_count"] == 4)
                windows = wait_for(lambda: value if len(value := mapped_windows()) == 2 else None)
                assert set(windows) <= set(old_windows)
                assert sorted((rectangle(w)[0], rectangle(w)[2]) for w in windows) == [(16,350),(976,350)]
                assert named("Grelot keyboard") == [panel]
                assert await owner(bus) == unique
                path.write_text(path.read_text().replace("behavior.max_visible=1", "behavior.max_visible=5"))
                assert await reload(bus) == (["behavior.max_visible"], {})
                await let_status(bus, lambda s: s["visible_count"] == 6 and not s["waiting_count"])
                assert result(await control(bus, "ToggleExpand", "a{sv}", target(left[0], "fake-0"))) == []
                assert await send(bus, "Fresh route and timeout", replaces=left[0], timeout=-1) == left[0]
                await let_status(bus, lambda s: s["retained_count"] == 1)
                rhs = await send(bus, "New default monitor")
                await let_status(bus, lambda s: s["visible_count"] == 6)
                assert result(await control(bus, "Dismiss", "a{sv}", target(rhs, "fake-1"))) == []
                for item in [*left, *right]:
                    assert result(await exchange(bus, "CloseNotification", "u", [item])) == []
    asyncio.run(run())


def test_m10_new_timeout_and_tag_policy_wait_for_new_revisions(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON + """config.auto_reload=false
behavior.default_timeout_ms=3000
behavior.max_visible=1
""")
        path = config_file(env)
        async with clients() as (bus,), daemon(env,bus) as (_, unique):
            seen = listen(bus, unique)
            blocker = await send(bus, "Present")
            previous = await send(bus, "Accepted with old default", timeout=-1)
            await let_status(bus, lambda s: s["waiting_count"] == 1)
            path.write_text(path.read_text().replace("3000", "120") + "compatibility.stack_tags=false\n")
            await reload(bus)
            assert result(await exchange(bus, "CloseNotification", "u", [blocker])) == []
            await let_status(bus, lambda s: s["visible_count"] == 1)
            await asyncio.sleep(.32)
            _, live = await snapshot(bus)
            assert live["visible_count"] == 1 and live["retained_count"] == 0
            assert await send(bus, "Replace with new default", replaces=previous, timeout=-1) == previous
            await let_status(bus, lambda s: s["retained_count"] == 1)
            hints = {"x-dunst-stack-tag": Variant("s", "fixture")}
            one = await send(bus, "Tag is disabled", hints=hints)
            two = await send(bus, "Second tagged item", hints=hints)
            assert one != two
            assert all(signal[2][1] == 3 for signal in seen)
            path.write_text(path.read_text().replace("stack_tags=false", "stack_tags=true"))
            await reload(bus)
            three = await send(bus, "First enabled", hints=hints)
            four = await send(bus, "Superseding enabled", hints=hints)
            async def superseded_new_revision():
                return any(signal[2] == [three, 4] for signal in seen)

            await until(superseded_new_revision)
            assert len({one, two, three, four}) == 4
            for still_live in (one, two, four):
                assert result(await exchange(bus, "CloseNotification", "u", [still_live])) == []
            await wait_signals(seen, 5)
            assert [signal[2] for signal in seen if signal[2][1] == 4] == [[three, 4]]
    asyncio.run(run())



def test_m10_live_id_budget_applies_with_close_acknowledgement_pending(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON + """config.auto_reload=false
limits.max_notifications=3
limits.reserved_critical_notifications=0
""")
        path = config_file(env)
        async with clients() as (bus,), daemon(env, bus) as (_, unique):
            seen = listen(bus, unique)
            live = [await send(bus, f"Live {i}") for i in range(3)]
            await let_status(bus, lambda s: s["visible_count"] == 3)
            with X11() as display:
                display.grab()
                try:
                    assert result(await exchange(bus, "CloseNotification", "u", [live[0]])) == []
                    rejected = await exchange(bus, "Notify", "susssasa{sv}i",
                                              ["Fixture", 0, "", "Before increase", "", [], {}, 0])
                    denied(rejected, ERR + "LimitsExceeded")
                    assert not seen
                    path.write_text(path.read_text().replace("max_notifications=3", "max_notifications=5"))
                    assert await reload(bus) == (["limits.max_notifications"], {})
                    extra = [await send(bus, f"Admitted {i}") for i in range(2)]
                    assert not seen
                finally:
                    display.ungrab()
            await wait_signals(seen, 1)
            assert seen[0][2] == [live[0], 3]
            for id_ in live[1:] + extra:
                assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []
    asyncio.run(run())


def test_m10_real_icon_resize_while_inline_and_progress_remain_live(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON + 'config.auto_reload=false\nlayout.icon_size=16\n')
        main_color, inline_color = 0xff1203, 0x05df75
        main = png(tmp_path / "main.png", main_color, (80,80))
        inline = png(tmp_path / "inline.png", inline_color, (90,70))
        path = config_file(env)
        async with clients() as (bus,), daemon(env, bus) as (_, unique):
            hint = {"image-path": variant(main.as_uri()), "value": Variant("i", 15),
                    "x-dunst-stack-tag": Variant("s", "fixture")}
            with X11() as display:
                first = await send(bus, "Media", f'<img src="{inline.as_uri()}" alt="Sample"/>', hints=hint)
                window, = wait_for(mapped_windows)
                wait_for(lambda: (r := colors(display, window))[main_color] == 256 and r[inline_color] > 4_500)
                original = rectangle(window)
                replace(path, COMMON + """config.auto_reload=false
layout.icon_size=48
layout.padding=26
progress.height=13
progress.animate=false
""")
                assert await reload(bus) == (["layout.icon_size", "layout.padding", "progress.animate", "progress.height"], {})
                wait_for(lambda: (r := colors(display, window))[main_color] == 2304 and r[inline_color] > 4_500)
                assert rectangle(window)[3] > original[3]
                second = await send(bus, "Latest media", "New revision",
                                    hints=hint | {"value": Variant("i", 75)})
                assert second != first
                assert await owner(bus) == unique
                await let_status(bus, lambda s: s["visible_count"] == 1)
    asyncio.run(run())


def test_m10_current_link_policy_blocks_a_pre_reload_confirmation(tmp_path):
    async def run():
        env, launched = handler_environment(tmp_path, COMMON + 'config.auto_reload=false\n'
                                                        'links.confirmation="always"\nlinks.on_open="keep"\n')
        path = config_file(env)
        async with clients() as (bus,), daemon(env, bus):
            live = await send(bus, body='<a href="https://example.test/fixture">Visible label</a>')
            window, = wait_for(mapped_windows)
            before = rectangle(window)[3]
            click(window, 30, 53)
            grown = wait_for(lambda: rectangle(window)[3] if rectangle(window)[3] > before else 0)
            move(window, 64, grown - 33)
            tool("xdotool", "mousedown", "1")
            try:
                path.write_text(path.read_text() + 'links.allowed_schemes=["http"]\n')
                assert await reload(bus) == (["links.allowed_schemes"], {})
            finally:
                tool("xdotool", "mouseup", "1")
            wait_for(lambda: rectangle(window)[3] == before)
            assert not launched.exists()
            click(window, 30, 53)
            assert not launched.exists()
            assert result(await exchange(bus, "CloseNotification", "u", [live])) == []
    asyncio.run(run())


def test_m10_fullscreen_reload_preserves_lock_precedence_and_stale_press(tmp_path, monkeypatch):
    async def run():
        with two_outputs(tmp_path, monkeypatch), X11() as display:
            app = map_x(display, floating=True)
            x11_fullscreen(app, True)
            env = environment(tmp_path, COMMON + 'config.auto_reload=false\nbehavior.fullscreen="suppress"\n')
            path = config_file(env)
            async with clients(count=2) as (bus, controls), daemon(env,bus) as (_, unique):
                seen = listen(bus, unique)
                action = ("default", "Open")
                one = await send(bus, "Fullscreen A", "Body", hints=located("left"), actions=action)
                two = await send(bus, "Visible B", "Body", hints=located("right"), actions=action)
                await let_status(bus, lambda s: s["visible_count"] == 1 and s["waiting_count"] == 1)
                await acquire(controls, "PRIVATE-reload-lock")
                path.write_text(path.read_text().replace('"suppress"', '"show"'))
                assert await reload(controls) == (["behavior.fullscreen"], {})
                assert not mapped_windows()
                await release(controls, "PRIVATE-reload-lock")
                await let_status(bus, lambda s: s["visible_count"] == 2)

                extra = await send(bus, "Another B", "Body", hints=located("right"), actions=action)
                await let_status(bus, lambda s: s["visible_count"] == 3)
                crowded = max(mapped_windows(), key=lambda window: (rectangle(window)[0], rectangle(window)[1]))
                move(crowded, 64, 56)
                tool("xdotool", "mousedown", "1")
                try:
                    path.write_text(path.read_text().replace('"show"', '"critical-only"') + "behavior.max_visible=1\n")
                    applied, _ = await reload(controls)
                    assert applied == ["behavior.fullscreen", "behavior.max_visible"]
                finally:
                    tool("xdotool", "mouseup", "1")
                await let_status(bus, lambda s: s["visible_count"] == 1 and s["waiting_count"] == 2)
                assert not seen
                x11_fullscreen(app, False)
                await let_status(bus, lambda s: s["visible_count"] == 2 and s["waiting_count"] == 1)
                for id_ in (one, two, extra):
                    assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []
    asyncio.run(run())


def test_m10_live_sound_volume_mute_and_future_requests(tmp_path, monkeypatch):
    from test_media import monitor, named_fixture, streams

    async def peak(capture, predicate):
        async def sample():
            amplitude = capture()
            return amplitude if predicate(amplitude) else None
        return await until(sample)

    async def run():
        with audio_server("pulseaudio", monkeypatch, tmp_path / "audio"):
            env = environment(tmp_path, COMMON + 'config.auto_reload=false\nsound.volume=1\n')
            env["XDG_DATA_HOME"] = str(tmp_path / "data")
            path = config_file(env)
            wav = synth_wav(tmp_path / "five.wav", seconds=4.8, amplitude=12000)
            named_fixture(env, wav, "reload-alert")
            async with clients() as (bus,), daemon(env,bus):
                with monitor() as capture:
                    await asyncio.sleep(.35)
                    await send(bus, "Live volume", hints={"sound-file": variant(wav)})
                    await streams(1)
                    loud = await peak(capture, lambda value: value > 10_000)
                    path.write_text(path.read_text().replace("volume=1", "volume=0.25"))
                    assert await reload(bus) == (["sound.volume"], {})
                    quiet = await peak(capture, lambda value: 1_800 < value < 5_000)
                    assert quiet < loud / 2

                    path.write_text(path.read_text() + 'sound.mode="off"\n')
                    assert await reload(bus) == (["sound.mode"], {})
                    await streams(0)
                    await send(bus, "Muted", hints={"sound-file": variant(wav)})
                    path.write_text(path.read_text().replace('mode="off"', 'mode="urgency"')
                                    + 'sound.normal="reload-alert"\n')
                    assert await reload(bus) == (["sound.mode", "sound.normal"], {})
                    await asyncio.sleep(.24)
                    assert not tool("pactl", "list", "short", "sink-inputs")
                    await send(bus, "New sound selection")
                    await streams(1)
                    await peak(capture, lambda value: 1_800 < value < 5_000)
    asyncio.run(run())


def test_m10_storage_provenance_reload_retention_and_purge(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON + "config.auto_reload=false\n")
        root = tmp_path / "storage"
        env["XDG_STATE_HOME"] = str(root)
        file = config_file(env)
        path = root / "grelot/pending.sqlite3"
        async with clients(count=2) as (bus, controls), daemon(env,bus):
            before = await send(bus, "Memory-only revision")
            assert not path.exists()
            file.write_text(file.read_text() + "pending.persistent=true\n")
            assert await reload(controls) == (["pending.persistent"], {})
            assert not named("Grelot recovery")
            a = await send(bus, "Close after disabling")
            b = await send(bus, "Replace after disabling")
            c = await send(bus, "Carry over")
            await committed(path, lambda values: len(values) == 3)
            file.write_text(file.read_text().replace("persistent=true", "persistent=false"))
            assert await reload(controls) == (["pending.persistent"], {})
            assert result(await exchange(bus, "CloseNotification", "u", [a])) == []
            assert await send(bus, "Memory-only update", replaces=b) == b
            await committed(path, lambda values: [record[2] for record in values] == ["Carry over"])
            assert c not in (a, b, before)

            with db(path) as sql:
                sql.execute("UPDATE pending SET original_timestamp=1")
            file.write_text(file.read_text() + "pending.max_age_hours=1\n")
            assert await reload(controls) == (["pending.max_age_hours"], {})
            await committed(path, lambda values: not values)
            file.write_text(file.read_text().replace("persistent=false", "persistent=true"))
            await reload(controls)
            assert await send(bus, "C03", "<b>Valid</b>", replaces=c) == c
            await committed(path, lambda values: len(values) == 1 and values[0][3] == "Valid")
            assert await send(bus, "C03", "<b>Malformed", replaces=c) == c
            await committed(path, lambda values: len(values) == 1 and values[0][3] == "")
            assert result(await control(controls, "PurgePending", "b", True)) == [1]
            await committed(path, lambda values: not values)
            assert (await snapshot(controls))[1]["pending_count"] == 4 - 1
            assert not named("Grelot recovery") and not named("Grelot recovered critical")
    asyncio.run(run())


def test_m10_recovery_setting_applies_only_at_next_start_and_honors_lock(tmp_path):
    async def run():
        env = environment(tmp_path, COMMON + """config.auto_reload=false
pending.persistent=true
pending.recovery="summary"
""")
        env["XDG_STATE_HOME"] = str(tmp_path / "state")
        path = config_file(env)
        with private_bus(tmp_path,env) as (_, address):
            env["DBUS_SYSTEM_BUS_ADDRESS"] = address
            async with clients(address) as (provider,), clients() as (bus,):
                session = LoginSession(ROOT + "/session/m10", env["DISPLAY"], False)
                await provide(provider, LoginManager([session], session.path))
                async with daemon(env, bus):
                    await send(bus, "Critical one", hints={"urgency": Variant("y", 2)})
                    await send(bus, "Critical two", hints={"urgency": Variant("y", 2)})
                async with daemon(env,bus):
                    await let_status(bus, lambda s: s["pending_count"] == 2)
                    wait_for(lambda: named("Grelot recovery"))
                    replace(path, path.read_text().replace('"summary"', '"replay-critical"'))
                    assert await reload(bus) == (["pending.recovery"], {})
                    assert not named("Grelot recovered critical")
                session.change(True)
                async with daemon(env, bus):
                    await let_status(bus, lambda s: s["locked"] and s["pending_count"] == 2)
                    assert not named("Grelot recovered critical") and not named("Grelot recovery")
                    session.change(False)
                    await let_status(bus, lambda s: not s["locked"])
                    assert not named("Grelot recovered critical")
                async with daemon(env, bus):
                    await let_status(bus, lambda s: s["pending_count"] == 2)
                    wait_for(lambda: len(named("Grelot recovered critical")) == 2)
    asyncio.run(run())


def test_m10_reload_expansion_duration_applies_to_both_directions(tmp_path):
    async def run():
        base = """config.auto_reload=false
animation.appear="none"
animation.dismiss="none"
animation.reposition_duration_ms=0
animation.expand_duration_ms=0
animation.easing="linear"
"""
        env = environment(tmp_path, base)
        path = config_file(env)
        async with clients() as (bus,), daemon(env, bus):
            id_ = await send(bus, "Still live", "A line for existing window geometry\n" * 50)
            window, = wait_for(mapped_windows)
            height = lambda: rectangle(window)[3]
            collapsed = height()
            replace(path, base.replace("expand_duration_ms=0", "expand_duration_ms=1100"))
            assert await reload(bus) == (["animation.expand_duration_ms"], {})
            for growing in (True, False):
                assert result(await control(bus, "ToggleExpand", "a{sv}", target(id_))) == []
                wait_for(lambda: collapsed + 24 < height() < 575, seconds=.85)
                wait_for(lambda: height() == (600 if growing else collapsed))
                assert mapped_windows() == [window]
            assert result(await exchange(bus, "CloseNotification", "u", [id_])) == []
    asyncio.run(run())
