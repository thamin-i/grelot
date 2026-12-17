"""Per-urgency files through D-Bus, the installed daemon, and captured playback."""

import asyncio

from dbus_next import Variant
import pytest

from test_audio import audio_server
from test_delivery import clients, daemon, mapped_windows, until
from test_media import backdrop, close, monitor, send, streams, synth_wav


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_relative_urgency_file_plays_on_first_display(tmp_path, monkeypatch, backend):
    async def run():
        with audio_server(backend, monkeypatch, tmp_path / "audio"):
            env = backdrop(tmp_path, extra='sound.mode="urgency"\nsound.normal_file="sounds/Töne soft.wav"\n')
            sounds = tmp_path / "config/grelot/sounds"
            sounds.mkdir()
            synth_wav(sounds / "Töne soft.wav", seconds=2)
            with monitor() as peak:
                async with clients() as (bus,), daemon(env, bus):
                    # Wait for the audio worker to connect before exercising its one-shot first display.
                    await asyncio.sleep(.35)
                    identifier = await send(bus, hints={"urgency": Variant("y", 1)})

                    async def shown():
                        return mapped_windows()

                    async def audible():
                        return peak() > 400

                    await until(shown)
                    await until(audible)
                    assert (await streams(1))[0]["properties"]["media.name"] == "Notification"
                    await close(bus, identifier)
                    await streams(0)

    asyncio.run(run())


def frequency(capture):
    """Measure the first continuous 100 ms of the 16 kHz monitor signal."""
    from array import array

    capture()
    samples = array("h", capture.captured)
    start = None
    last = -1
    for index, value in enumerate(samples):
        if abs(value) > 400:
            if start is None:
                start = index
            last = index
        # A silent buffer at startup is not part of the tone. Two milliseconds
        # is much longer than any fixture spends near a zero crossing.
        if start is not None and index - last >= 32:
            start = None
        if start is not None and index + 1 - start == 1600:
            signs = [v > 0 for v in samples[start:index + 1] if abs(v) > 150]
            return sum(a != b for a, b in zip(signs, signs[1:])) * 5
    return None


async def clear_monitor(capture):
    await streams(0)
    clock = asyncio.get_running_loop().time
    quiet_since = clock()

    async def drained():
        nonlocal quiet_since
        if capture() > 128:
            quiet_since = clock()
        return clock() - quiet_since >= .18

    await until(drained)
    capture.captured.clear()


async def verify_tone(capture, expected):
    from test_media import inputs

    if expected is None:
        await asyncio.sleep(.35)
        assert not inputs() and capture() == 0
        return

    async def captured_frequency():
        return frequency(capture)

    measured = await until(captured_frequency)
    assert measured == pytest.approx(expected, abs=30)
    assert (await streams(1))[0]["properties"]["media.name"] == "Notification"


async def verify_notification(bus, capture, hints, expected):
    await clear_monitor(capture)
    identifier = await send(bus, hints=hints)

    async def shown():
        return mapped_windows()

    await until(shown)
    await verify_tone(capture, expected)
    await close(bus, identifier)


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_urgency_tone_mapping_preference_and_suppression(tmp_path, monkeypatch, backend):
    from pathlib import Path
    from test_media import named_fixture, variant

    async def run():
        with audio_server(backend, monkeypatch, tmp_path / "audio"):
            low = synth_wav(tmp_path / "low.wav", seconds=1.5, period=64)
            urgent = synth_wav(tmp_path / "urgent.wav", seconds=1.5, period=12)
            normal = Path("tests/fixtures/m06-tone.ogg").resolve()
            sender = synth_wav(tmp_path / "sender.wav", seconds=1.5, period=16)
            sender_tone = synth_wav(tmp_path / "sender-event.wav", seconds=1.5, period=20)
            theme_tone = synth_wav(tmp_path / "urgency-theme.wav", seconds=1.5, period=40)
            missing = tmp_path / "missing.wav"
            source_hint = {"sound-file": variant(sender), "sound-name": variant("fixture-sender")}
            paths = (f'sound.low_file="{low}"\nsound.normal_file="{normal}"\n'
                     f'sound.critical_file="{urgent}"\n')
            env = backdrop(tmp_path)
            named_fixture(env, sender_tone, "fixture-sender")
            named_fixture(env, theme_tone, "fixture-fallback").with_name("fixture-disabled.disabled").touch()
            for preference, expected in (
                ("", 1000), ('sound.prefer="sender"\n', 1000), ('sound.prefer="configured"\n', 710),
            ):
                settings = 'sound.mode="urgency"\nsound.normal="fixture-fallback"\n' + preference
                backdrop(tmp_path, extra=settings + paths)
                with monitor() as capture:
                    async with clients() as (bus,), daemon(env, bus):
                        await asyncio.sleep(.35)
                        await verify_notification(bus, capture, source_hint, expected)
                        if expected == 1000:
                            await verify_notification(bus, capture, {"sound-name": variant("fixture-sender")}, 800)
                            await verify_notification(bus, capture, {"sound-name": variant("fixture-disabled")}, None)
                        else:
                            await verify_notification(bus, capture, {"sound-name": variant("fixture-disabled")}, 710)
                            for urgency, tone in [(0, 250), (1, 710), (2, 1330)]:
                                hints = {"urgency": Variant("y", urgency)}
                                await verify_notification(bus, capture, hints, tone)
                                await verify_notification(bus, capture, hints | source_hint, tone)
                                await verify_notification(bus, capture, hints | {"suppress-sound": Variant("b", True)}, None)
                        await verify_notification(bus, capture, {}, 710)
                backdrop(tmp_path, extra=settings + (f'sound.normal_file="{missing}"\n' if expected == 710 else ''))
                with monitor() as capture:
                    async with clients() as (bus,), daemon(env, bus):
                        await asyncio.sleep(.35)
                        await verify_notification(bus, capture, source_hint, 1000)
                        await verify_notification(bus, capture, {"sound-name": variant("fixture-sender")}, 800)
                        await verify_notification(bus, capture, {}, 400)
                        await verify_notification(bus, capture, {"urgency": Variant("y", 0)}, None)
                        if expected == 710:
                            missing.write_bytes(low.read_bytes())
                            await verify_notification(bus, capture, {}, 250)
            empty_files = ('sound.mode="urgency"\nsound.low_file=""\nsound.normal=""\n'
                           'sound.low="fixture-fallback"\nsound.critical="fixture-fallback"\n')
            backdrop(tmp_path, extra=empty_files)
            with monitor() as capture:
                async with clients() as (bus,), daemon(env, bus):
                    await asyncio.sleep(.35)
                    for urgency, expected in [(0, 400), (1, None), (2, 400)]:
                        await verify_notification(bus, capture, {"urgency": Variant("y", urgency)}, expected)
            for extra, hints, tone in (
                ("", {"urgency": Variant("y", 2)}, None),
                ('sound.prefer="configured"\n' + paths, source_hint, 1000),
                ('sound.prefer="configured"\n' + paths, {}, None),
                ('sound.prefer="sender"\n' + paths, {}, None),
                ('sound.mode="off"\n' + paths, source_hint, None),
                ('sound.mode="urgency"\nsound.volume=0\n' + paths, source_hint, None),
            ):
                backdrop(tmp_path, extra=extra)
                with monitor() as capture:
                    async with clients() as (bus,), daemon(env, bus):
                        await asyncio.sleep(.35)
                        await verify_notification(bus, capture, hints, tone)

    asyncio.run(run())


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_unusable_configured_files_leave_toasts_and_sender_audio_available(tmp_path, monkeypatch, backend):
    import os
    from test_media import inputs, variant
    from test_reload_runtime import config_file, reload

    missing = tmp_path / "PRIVATE-missing.wav"
    empty = tmp_path / "PRIVATE-empty.wav"
    empty.touch()
    corrupt = tmp_path / "PRIVATE-corrupt.wav"
    corrupt.write_bytes(b"RIFF\x20\x00\x00\x00WAVEinvalid")
    unsupported = tmp_path / "PRIVATE-unsupported.mp3"
    unsupported.write_bytes(b"ID3\x03\x00\x00\x00\x00\x00\x00")
    large = tmp_path / "PRIVATE-oversize.wav"
    with large.open("wb") as handle:
        handle.truncate((8 << 20) + 1)
    unreadable = synth_wav(tmp_path / "PRIVATE-unreadable.wav")
    unreadable.chmod(0)
    directory = tmp_path / "PRIVATE-directory"
    directory.mkdir()
    fifo = tmp_path / "PRIVATE-fifo"
    os.mkfifo(fifo)
    sender = synth_wav(tmp_path / "sender.wav", seconds=1.5, period=16)

    async def run():
        with audio_server(backend, monkeypatch, tmp_path / "audio"):
            settings = 'config.auto_reload=false\nsound.mode="urgency"\nsound.prefer="configured"\n'
            env = backdrop(tmp_path, extra=settings)
            path = config_file(env)
            initial_config = path.read_text()
            with monitor() as capture:
                async with clients() as (bus,), daemon(env, bus):
                    await asyncio.sleep(.35)
                    for bad in [missing, unreadable, empty, corrupt, large, unsupported, directory, fifo, "/dev/zero"]:
                        path.write_text(initial_config + f'sound.normal_file="{bad}"\n')
                        assert await reload(bus) == (["sound.normal_file"], {})
                        await clear_monitor(capture)
                        identifier = await send(bus, hints={"sound-file": variant(sender)})

                        async def shown():
                            return mapped_windows()

                        await until(shown)
                        await verify_tone(capture, 1000)
                        assert all("PRIVATE" not in str(value) for stream in inputs() for value in stream["properties"].values())
                        await close(bus, identifier)

    asyncio.run(run())


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
@pytest.mark.parametrize("automatic", [False, True])
def test_reload_applies_sound_selection_to_new_revisions(tmp_path, monkeypatch, backend, automatic):
    from test_control_runtime import control, denied, let_status, result
    from test_delivery import CONTROL
    from test_media import variant
    from test_presentation import rectangle
    from test_reload_runtime import config_file, reload, replace

    before = synth_wav(tmp_path / "prior.wav", period=32, seconds=2.5)
    after = synth_wav(tmp_path / "next.wav", period=20)
    sender = synth_wav(tmp_path / "sender.wav", period=16)
    initial = ('sound.mode="urgency"\nbehavior.max_visible=1\n'
               f'config.auto_reload={str(automatic).lower()}\nsound.normal_file="{before}"\n'
               f'sound.critical_file="{after}"\n')
    hint = {"sound-file": variant(sender)}

    async def run():
        with audio_server(backend, monkeypatch, tmp_path / "audio"):
            env = backdrop(tmp_path, extra=initial)
            path = config_file(env)
            old = path.read_text()
            changed = old.replace(f'normal_file="{before}"', f'normal_file="{after}"')
            changed += 'sound.prefer="configured"\n'
            with monitor() as capture:
                async with clients() as (bus,), daemon(env, bus):
                    await asyncio.sleep(.35)
                    blocker = await send(bus)
                    await verify_tone(capture, 500)
                    first_stream = (await streams(1))[0]["index"]
                    queued = await send(bus)
                    await let_status(bus, lambda s: s["visible_count"] == s["waiting_count"] == 1)
                    if automatic:
                        # A restart-only change makes watcher completion observable without calling Reload.
                        changed = changed.replace('behavior.icon_mode="multi"', 'behavior.icon_mode="static"')
                        replace(path, changed)
                        await let_status(bus, lambda s: "behavior.icon_mode" in s["restart_pending"])
                    else:
                        replace(path, changed)
                        assert await reload(bus) == (["sound.normal_file", "sound.prefer"], {})
                    assert (await streams(1))[0]["index"] == first_stream
                    await clear_monitor(capture)
                    await verify_tone(capture, None)
                    await close(bus, blocker)
                    await verify_tone(capture, 500)
                    await clear_monitor(capture)
                    assert await send(bus, id=queued, hints=hint) == queued
                    await verify_tone(capture, 800)
                    await clear_monitor(capture)
                    await send(bus, id=queued, hints=hint | {"value": Variant("i", 50)})
                    await verify_tone(capture, None)
                    await send(bus, id=queued, hints=hint | {"urgency": Variant("y", 2)})
                    await verify_tone(capture, 800)
                    await clear_monitor(capture)
                    await send(bus, id=queued, hints=hint | {"urgency": Variant("y", 2)})
                    await verify_tone(capture, None)
                    window, = mapped_windows()
                    previous_position = rectangle(window)
                    replace(path, changed + 'layout.margin=48\n')
                    applied, _ = await reload(bus)
                    assert applied == ["layout.margin"]

                    async def reflowed():
                        return window in mapped_windows() and rectangle(window) != previous_position

                    await until(reflowed)
                    await verify_tone(capture, None)
                    assert result(await control(bus, "OpenPending")) == []
                    await verify_tone(capture, None)
                    await close(bus, queued)

                    replace(path, changed + 'sound.low_file="../invalid.wav"\n')
                    denied(await control(bus, "Reload"), CONTROL + ".Error.InvalidConfig")
                    await verify_notification(bus, capture, hint, 800)

    asyncio.run(run())


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_configured_sound_stops_on_hold_and_skips_playback_without_audio(tmp_path, monkeypatch, backend):
    from conftest import tool
    from test_control_runtime import let_status
    from test_delivery import X11
    from test_suppression import acquire, map_x, release, x11_fullscreen

    clip = synth_wav(tmp_path / "tone.wav", seconds=2, period=32)

    async def run():
        env = None
        with audio_server(backend, monkeypatch, tmp_path / "audio"), X11() as display:
            env = backdrop(tmp_path, extra=(f'sound.mode="urgency"\nsound.normal_file="{clip}"\n'
                                            'behavior.fullscreen="suppress"\n'))
            async with clients() as (bus,), daemon(env, bus):
                await asyncio.sleep(.35)
                with monitor() as capture:
                    identifier = await send(bus)
                    await verify_tone(capture, 500)
                    await acquire(bus, "PRIVATE-configured-sound-hold")
                    await clear_monitor(capture)
                    waiting = await send(bus)
                    await verify_tone(capture, None)
                    await release(bus, "PRIVATE-configured-sound-hold")
                    await verify_tone(capture, None)
                    await close(bus, identifier)
                    await close(bus, waiting)
                    window = map_x(display)
                    x11_fullscreen(window, True)
                    await asyncio.sleep(.12)
                    held = await send(bus)
                    await let_status(bus, lambda s: s["visible_count"] == 0)
                    await verify_tone(capture, None)
                    x11_fullscreen(window, False)
                    await let_status(bus, lambda s: s["visible_count"] == 1)
                    await verify_tone(capture, None)
                    await close(bus, held)
                    tool("pactl", "set-sink-mute", "m01", "1")
                    await verify_notification(bus, capture, {}, None)
                    tool("pactl", "set-sink-mute", "m01", "0")
                    await verify_notification(bus, capture, {}, 500)

        async with clients() as (bus,), daemon(env, bus):
            identifier = await send(bus)

            async def shown():
                return mapped_windows()

            await until(shown)
            with audio_server(backend, monkeypatch, tmp_path / "audio"), monitor() as capture:
                await asyncio.sleep(.65)
                await verify_tone(capture, None)
                await close(bus, identifier)
                await verify_notification(bus, capture, {}, 500)

    asyncio.run(run())


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_configured_audio_shares_mixed_media_capacity(tmp_path, monkeypatch, backend):
    from test_resilience import mixed_media_saturation

    mixed_media_saturation(tmp_path, monkeypatch, backend, configured=True)


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_configured_audio_obeys_replacement_policies(tmp_path, monkeypatch, backend):
    first = synth_wav(tmp_path / "normal.wav", seconds=.6, period=32)
    second = synth_wav(tmp_path / "low.wav", seconds=.6, period=20)
    low = {"urgency": Variant("y", 0)}
    critical = {"urgency": Variant("y", 2)}
    # The Rust test checks the exact default boundary. Allow room for real sink buffering here.
    cooldown_ms = 4000

    async def run():
        with audio_server(backend, monkeypatch, tmp_path / "audio"):
            for policy in ("never", "always", "cooldown"):
                settings = (f'sound.mode="urgency"\nsound.normal_file="{first}"\n'
                            f'sound.low_file="{second}"\nsound.critical_file="{second}"\n'
                            f'sound.on_replace="{policy}"\nsound.cooldown_ms={cooldown_ms}\n')
                env = backdrop(tmp_path, extra=settings)
                with monitor() as capture:
                    async with clients() as (bus,), daemon(env, bus):
                        await asyncio.sleep(.35)
                        clock = asyncio.get_running_loop().time
                        sent = clock()
                        identifier = await send(bus)
                        await verify_tone(capture, 500)
                        confirmed_by = clock()
                        await clear_monitor(capture)
                        if policy == "never":
                            await send(bus, id=identifier, hints=critical)
                            await verify_tone(capture, None)
                        elif policy == "always":
                            await send(bus, id=identifier)
                            await verify_tone(capture, 500)
                        else:
                            assert (clock() - sent) * 1000 < cooldown_ms
                            await send(bus, id=identifier, hints=low)
                            await verify_tone(capture, None)
                            await asyncio.sleep(max(0, confirmed_by + cooldown_ms / 1000 - clock()))
                            await verify_tone(capture, None)
                            await send(bus, id=identifier, hints=low)
                            await verify_tone(capture, 800)
                        await close(bus, identifier)

    asyncio.run(run())
