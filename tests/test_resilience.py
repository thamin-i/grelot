"""Focused M11 pressure and recovery checks against the real daemon."""

import asyncio
from contextlib import suppress
from pathlib import Path
import signal
import time

from dbus_next import MessageType, Variant
from dbus_next.constants import PropertyAccess
from dbus_next.service import dbus_property, signal as dbus_signal
import pytest

from conftest import wait_for
from rehearsal import MEMORY, processes, read_status
from test_audio import audio_server
from test_control_runtime import control, let_status, named, result
from test_delivery import BIN, CONTROL, ERR, X11, clients, daemon, environment, exchange, mapped_windows, owner, private_bus, until
from test_media import colors, monitor, raw, streams, synth_wav, variant
from test_presentation import listen, send, wait_signals
from test_reload_runtime import config_file, replace, snapshot
from test_storage_runtime import committed, profile, rows, seed
from test_suppression import (
    LOGIN, ROOT, LoginManager, LoginSession, acquire, finish_locker, locker_fixture, locker_started, provide,
    release, state,
)


async def close(bus, ident):
    assert result(await exchange(bus, "CloseNotification", "u", [ident])) == []


def test_large_unbroken_body_can_present_and_shut_down(tmp_path):
    async def run():
        env = environment(tmp_path, MEMORY + 'animation.enabled=false\n')
        async with clients() as (bus,):
            async with daemon(env, bus) as (process, unique):
                seen = listen(bus, unique)
                ident = await send(bus, "Long body", "A" * 720_000)
                wait_for(mapped_windows, seconds=5)
                await close(bus, ident)
                await wait_signals(seen, 1)
                assert seen[0][2] == [ident, 3]
            assert process.returncode == 0

    asyncio.run(run())


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_m11_lost_acquisition_reply_waits_for_real_audio_ack(tmp_path, monkeypatch, backend):
    async def run():
        with audio_server(backend, monkeypatch, tmp_path / "audio", protocol=True) as audio:
            wav = synth_wav(tmp_path / "hold-tone.wav", seconds=5, amplitude=12000)
            env, marker = locker_fixture(tmp_path, environment(tmp_path, MEMORY), "gate-locker")
            helper = tmp_path / "launcher.py"
            helper.write_text(
                "import runpy, secrets, sys\n"
                "secrets.token_hex = lambda size: 'PRIVATE-gate-own-hold'\n"
                "sys.argv = [sys.argv[1]]\n"
                "runpy.run_path(sys.argv[0], run_name='__main__')\n"
            )
            async with clients(count=2) as (bus, observer), daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                await asyncio.sleep(.40)
                ident = await send(bus, "Tone live before lock", timeout=0, hints={"sound-file": variant(wav)})
                await streams(1)
                audio.send_signal(signal.SIGSTOP)
                child = None
                try:
                    child = await asyncio.create_subprocess_exec("/usr/bin/python3", helper,
                        Path("support/i3/grelot-lock.py").resolve(), env=env,
                        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
                    await locker_started(marker)
                    assert child.returncode is None and await state(observer, "PRIVATE-gate-own-hold") == "pending"
                    assert not mapped_windows() and not named("Grelot Pending")
                    held = asyncio.create_task(acquire(observer, "PRIVATE-gate-unrelated-hold"))
                    async def unrelated_is_pending():
                        return await state(bus, "PRIVATE-gate-unrelated-hold") == "pending"
                    await until(unrelated_is_pending)
                    raced = await send(bus, "Accepted while acknowledgment is delayed", timeout=0,
                                       hints={"sound-file": variant(wav)})
                    assert raced != ident and not held.done() and not seen
                finally:
                    audio.send_signal(signal.SIGCONT)
                await asyncio.wait_for(held, 5)
                await streams(0)
                assert await state(bus, "PRIVATE-gate-own-hold") == "active"
                assert await state(bus, "PRIVATE-gate-unrelated-hold") == "active"
                err = await finish_locker(child, marker, 0)
                assert b"suppression is unconfirmed" in err and b"Could not confirm release" not in err
                assert await state(bus, "PRIVATE-gate-own-hold") == "absent"
                assert await state(bus, "PRIVATE-gate-unrelated-hold") == "active"
                await let_status(bus, lambda s: s["locked"] and s["visible_count"] == 0)
                await release(observer, "PRIVATE-gate-unrelated-hold")
                await let_status(bus, lambda s: not s["locked"] and s["visible_count"] == 2)
                await asyncio.sleep(.28)
                await streams(0)
                for live in (ident, raced):
                    await close(bus, live)
                await wait_signals(seen, 2)
                assert [event[2] for event in seen] == [[ident, 3], [raced, 3]]
                print(f"LOCK RACE {backend}: bounded acquisition reply expired; pending hold observed; unrelated hold preserved")
    asyncio.run(run())


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_m11_mixed_media_saturation_responsive_lock_close_and_recovery(tmp_path, monkeypatch, backend):
    mixed_media_saturation(tmp_path, monkeypatch, backend, configured=False)


def mixed_media_saturation(tmp_path, monkeypatch, backend, *, configured):
    from PIL import Image
    from random import Random

    picture = tmp_path / "detail.png"
    Image.frombytes("RGB", (2048, 1024), Random(18).randbytes(2048 * 1024 * 3)).save(picture, compress_level=0)
    wav = synth_wav(tmp_path / "tone.wav", seconds=5, amplitude=12000)
    body = f'<img src="{picture.as_uri()}" alt="Local image"/>' * 46
    sound_hint = {} if configured else {"sound-file": variant(wav)}
    sound_settings = f'sound.mode="urgency"\nsound.normal_file="{wav}"\n' if configured else ""
    hints = {"image-path": variant(picture)} | sound_hint

    async def run():
        with audio_server(backend, monkeypatch, tmp_path / "audio"), X11() as display:
            env = environment(tmp_path, MEMORY + sound_settings)
            async with clients(count=2) as (bus, observer), daemon(env, bus) as (process, unique):
                seen = listen(bus, unique)
                await asyncio.sleep(.38)
                peak = 0
                child_peak_kib = 0
                sampled = set()
                async def observe():
                    nonlocal peak, child_peak_kib
                    while True:
                        observed = processes(process.pid)
                        peak = max(peak, len(observed))
                        sampled.update(observed)
                        total = 0
                        for pid in observed:
                            with suppress(ProcessLookupError, FileNotFoundError, StopIteration):
                                total += read_status(pid).get("VmRSS", 0)
                        child_peak_kib = max(child_peak_kib, total)
                        await asyncio.sleep(.002)
                sampler = asyncio.create_task(observe())
                try:
                    live = [await send(bus, f"Mixed local fixture {number}", body, timeout=0, hints=hints)
                            for number in range(5)]
                    async def saturated():
                        return peak >= 2
                    await until(saturated)
                    started = time.monotonic()
                    await close(bus, live[1])
                    await acquire(observer, "PRIVATE-gate-media")
                    elapsed_ms = (time.monotonic() - started) * 1000
                    await let_status(bus, lambda s: s["locked"] and not s["visible_count"])
                    assert not mapped_windows()
                    for ident in live[2:]:
                        await close(bus, ident)
                    assert await send(bus, "Ready after pressure", replaces=live[0], timeout=0,
                                      hints={"image-data": raw(0xDB3209)}) == live[0]
                    async def drained():
                        return not processes(process.pid) and all(not Path(f"/proc/{pid}").exists() for pid in sampled)
                    await until(drained)
                    await streams(0)
                    await release(observer, "PRIVATE-gate-media")
                    await let_status(bus, lambda s: s["visible_count"] == 1)
                    window, = wait_for(mapped_windows)
                    wait_for(lambda: colors(display, window)[0xDB3209] >= 16)
                    await streams(0)
                    await close(bus, live[0])
                    await wait_signals(seen, 5)
                    assert {entry[2][0] for entry in seen} == set(live)
                    assert all(entry[2][1] == 3 for entry in seen)
                    fresh = await send(bus, "New sound recovers", timeout=0, hints=sound_hint)
                    await streams(1)
                    await close(bus, fresh)
                    await streams(0)
                    await until(drained)
                    assert peak == 2 and child_peak_kib > 0
                    print(f"MEDIA MIX {backend}: child peak={peak}; child RSS peak={child_peak_kib} KiB; daemon HWM={read_status(process.pid)['VmHWM']} KiB; close and hold={elapsed_ms:.3f} ms")
                finally:
                    sampler.cancel()
                    with suppress(asyncio.CancelledError):
                        await sampler
    asyncio.run(run())


def test_m11_committed_purge_survives_abrupt_exit_after_acknowledgment(tmp_path):
    async def run():
        env, path = profile(tmp_path, mode="summary")
        async with clients(count=2) as (bus, observer):
            await seed(bus, env, path, 45)
            async with daemon(env, bus) as (process, _):
                wait_for(lambda: named("Grelot recovery"))
                await let_status(bus, lambda s: s["pending_count"] == 45)
                assert result(await control(bus, "OpenPending")) == []
                wait_for(lambda: named("Grelot Pending"))
                await send(bus, "Live revision before cutoff", timeout=0)
                await committed(path, lambda all_rows: len(all_rows) == 46)
                assert result(await control(observer, "PurgePending", "b", True)) == [46]
                assert rows(path) == []
                process.kill()
                await process.wait()
            async with daemon(env, bus):
                assert rows(path) == [] and not named("Grelot recovery")
                await let_status(bus, lambda s: s["pending_count"] == 0)
                fresh = await send(bus, "New revision after acknowledged cutoff", timeout=0)
                await committed(path, lambda all_rows: len(all_rows) == 1 and all_rows[0][2] == "New revision after acknowledged cutoff")
                await close(bus, fresh)
                await committed(path, lambda all_rows: not all_rows)
                print("PURGE RACE: 46 deleted, acknowledgment observed, abrupt stop, empty recovery, later save")
    asyncio.run(run())


def test_m11_diagnostic_stderr_recovers_without_blocking_live_operations(tmp_path):
    import os
    async def run():
        reader, writer = os.pipe()
        os.set_blocking(writer, False)
        while True:
            try:
                os.write(writer, bytes(4096))
            except BlockingIOError:
                break
        os.set_blocking(writer, True)
        os.set_blocking(reader, False)
        env = environment(tmp_path, MEMORY + 'limits.max_notifications=8\nlimits.reserved_critical_notifications=0\n')
        proc = None
        try:
            async with clients(count=2) as (bus, observer):
                proc = await asyncio.create_subprocess_exec(BIN / "grelot", env=env,
                    stdout=asyncio.subprocess.PIPE, stderr=writer)
                os.close(writer)
                writer = None
                unique = await until(lambda: owner(bus))
                baseline = read_status(proc.pid)["VmHWM"]
                seen = listen(bus, unique)
                notices = [await send(bus, f"PRIVATE_initial_{n}", timeout=0) for n in range(8)]
                await let_status(observer, lambda s: s["pending_count"] == 8)
                for n in range(330):
                    denied = await exchange(bus, "Notify", "susssasa{sv}i",
                        ["PRIVATE_sender", 0, "", f"PRIVATE_refusal_{n}", "PRIVATE_body", [], {}, 0])
                    assert denied.error_name.endswith(".LimitsExceeded")
                await acquire(observer, "PRIVATE-log-hold")
                await let_status(observer, lambda s: s["locked"] and s["visible_count"] == 0)
                assert not mapped_windows()
                for ident in notices:
                    await close(bus, ident)
                await wait_signals(seen, len(notices))
                assert len(seen) == len(notices)
                await release(observer, "PRIVATE-log-hold")

                captured = bytearray()
                async def count_recovered():
                    while True:
                        try:
                            chunk = os.read(reader, 65536)
                        except BlockingIOError:
                            break
                        if not chunk:
                            break
                        captured.extend(chunk)
                    return b"diagnostics dropped count=" in captured
                await until(count_recovered, seconds=5)
                replace(config_file(env), MEMORY + 'layout.margin="PRIVATE_invalid_value"\n')
                response = await control(observer, "Reload")
                assert response.error_name == CONTROL + ".Error.InvalidConfig"
                assert not any("PRIVATE" in str(field) for field in response.body)
                async def config_diagnostic():
                    await count_recovered()
                    return b"reload_rejected" in captured
                await until(config_diagnostic)
                renewed = await send(bus, "Renewed delivery", timeout=0)
                await let_status(observer, lambda s: s["visible_count"] == 1)
                await close(bus, renewed)
                await wait_signals(seen, len(notices) + 1)
                assert not b"PRIVATE" in captured
                growth = read_status(proc.pid)["VmHWM"] - baseline
                os.close(reader)
                reader = None
                refused = await control(observer, "Reload")
                assert refused.error_name == CONTROL + ".Error.InvalidConfig"
                renewed = await send(bus, "Delivery with closed stderr", timeout=0)
                assert await send(bus, "Revision with closed stderr", replaces=renewed, timeout=0) == renewed
                await close(bus, renewed)
                await wait_signals(seen, len(notices) + 2)
                print(f"DIAGNOSTICS: 330 refused arrivals; drop count recovered; closed stderr responsive; HWM delta={growth} KiB")
                proc.terminate()
                out, _ = await asyncio.wait_for(proc.communicate(), 4)
                assert not out and proc.returncode == 0
        finally:
            if writer is not None:
                os.close(writer)
            if reader is not None:
                os.close(reader)
            if proc is not None and proc.returncode is None:
                proc.kill()
                await proc.wait()
    asyncio.run(run())


@pytest.mark.parametrize("persistent", [False, True])
def test_m11_count_ceiling_and_reserve(tmp_path, persistent):
    async def run():
        env, path = profile(tmp_path, enabled=persistent, extra=MEMORY.split("\n", 1)[1] + "behavior.max_visible=1\n")
        async with clients(count=2) as (bus, observer), daemon(env, bus) as (_, unique):
            seen = listen(bus, unique)
            ordinary = [await send(bus, "Ordinary count fixture", timeout=0) for _ in range(990)]
            rejected = await exchange(observer, "Notify", "susssasa{sv}i",
                ["Fixture", 0, "", "Refuse ordinary beyond reserve", "", [], {}, 0])
            assert rejected.error_name == ERR + "LimitsExceeded"
            critical = [await send(bus, "Critical count fixture", timeout=0,
                hints={"urgency": Variant("y", 2)}) for _ in range(10)]
            _, at_capacity = await let_status(
                bus,
                lambda status: status["pending_count"] == 1000
                and status["visible_count"] == 1
                and status["waiting_count"] == 999,
            )
            refused = await exchange(observer, "Notify", "susssasa{sv}i", ["Fixture", 0, "", "Beyond total", "", [],
                {"urgency": Variant("y", 2)}, 0])
            assert refused.error_name == ERR + "LimitsExceeded"
            assert (await snapshot(observer))[1] == at_capacity and not seen
            await close(bus, ordinary[0])
            await wait_signals(seen, 1)
            assert seen[0][2] == [ordinary[0], 3]
            if persistent:
                # The flood can fill the asynchronous save queue. A confirmed
                # purge establishes an ordered cutoff before measuring recovery.
                deleted, = result(await control(observer, "PurgePending", "b", True))
                assert 0 <= deleted <= 999 and rows(path) == []
                assert (await snapshot(observer))[1]["pending_count"] == 999
                assert len(seen) == 1
            valid = await send(bus, "Capacity recovered", timeout=0)
            assert valid not in ordinary + critical
            await let_status(bus, lambda status: status["pending_count"] == 1000)
            if persistent:
                await committed(path, lambda all_rows: any(row[2] == "Capacity recovered" for row in all_rows))
            else:
                assert not path.exists()
            await close(bus, valid)
            await wait_signals(seen, 2)
            assert seen[-1][2] == [valid, 3]
            print(f"COUNT ordinary=990 total=1000 persistent={persistent} recovered=true")
    asyncio.run(run())


@pytest.mark.parametrize("custom", [False, True])
def test_m11_payload_ceiling_and_capacity_warning(tmp_path, custom):
    async def run():
        base = MEMORY + "behavior.max_visible=1\n"
        if custom:
            base += "limits.max_payload_memory_mib=3\nlimits.reserved_critical_memory_mib=1\n"
        ordinary_count, critical_count = (2, 1) if custom else (65, 2)
        env = environment(tmp_path, base)
        payload = "X" * 1_000_000

        async def submit(bus, label, urgency, ident=0, image=None, data=payload):
            hints = {"urgency": Variant("y", urgency)}
            if image is not None:
                hints["image-data"] = image
            return await exchange(bus, "Notify", "susssasa{sv}i",
                [data, ident, "", label, "Readable fixture", [], hints, 0])

        async with clients(count=2) as (bus, observer), daemon(env, bus) as (_, unique):
            seen = listen(bus, unique)
            ordinary = [result(await submit(bus, "Ordinary bytes", 1))[0] for _ in range(ordinary_count)]
            refuse = await submit(observer, "Beyond ordinary bytes", 1)
            assert refuse.error_name == ERR + "LimitsExceeded"
            warning, = wait_for(lambda: named("Grelot capacity"))
            critical = [result(await submit(bus, "Reserved bytes", 2))[0] for _ in range(critical_count)]
            _, before = await let_status(observer, lambda status: status["visible_count"] == 1
                                         and status["pending_count"] == ordinary_count + critical_count)
            assert (await submit(observer, "Beyond total bytes", 2)).error_name == ERR + "LimitsExceeded"
            assert (await submit(bus, "Rejected urgency downgrade", 1, critical[0])).error_name == ERR + "LimitsExceeded"
            assert (await snapshot(observer))[1] == before and not seen
            await acquire(observer, "PRIVATE-payload-warning")
            assert not named("Grelot capacity") and not mapped_windows()
            assert (await submit(observer, "Locked rejection", 1)).error_name == ERR + "LimitsExceeded"
            assert not named("Grelot capacity")
            await release(observer, "PRIVATE-payload-warning")
            await let_status(bus, lambda s: s["visible_count"] == 1)
            assert not named("Grelot capacity") or warning not in named("Grelot capacity")
            await close(bus, ordinary[0])
            await wait_signals(seen, 1)
            assert seen[-1][2] == [ordinary[0], 3]
            accepted, = result(await submit(bus, "Bytes reused", 1, image=raw(0xDB3209)))
            await close(bus, accepted)
            assert await owner(bus) == unique
    asyncio.run(run())


def test_m11_invalid_reserve_keeps_running_configuration(tmp_path):
    async def run():
        env = environment(tmp_path, MEMORY)
        async with clients() as (bus,), daemon(env, bus):
            ident = await send(bus, "Visible before invalid reload", timeout=0)
            before = await snapshot(bus)
            replace(config_file(env), MEMORY + "limits.max_notifications=8\nlimits.reserved_critical_notifications=8\n")
            refused = await control(bus, "Reload")
            assert refused.error_name == CONTROL + ".Error.InvalidConfig"
            assert await snapshot(bus) == before
            assert await send(bus, "Existing work is valid", replaces=ident, timeout=0) == ident
            await close(bus, ident)
    asyncio.run(run())


def test_m11_live_animation_and_deadline_return_to_idle(tmp_path):
    async def run():
        env = environment(tmp_path, MEMORY + 'animation.appear="slide"\nanimation.appear_duration_ms=900\n'
                          'animation.dismiss="none"\n')
        async with clients() as (bus,), daemon(env, bus) as (process, unique):
            seen = listen(bus, unique)

            def main_context_switches():
                proc = read_status(process.pid)
                return proc["voluntary_ctxt_switches"] + proc["nonvoluntary_ctxt_switches"]

            async def observe():
                before = main_context_switches()
                await asyncio.sleep(.60)
                return main_context_switches() - before

            await asyncio.sleep(.25)
            idle = await observe()
            ident = await send(bus, "Visible-time fixture", timeout=1400)
            wait_for(mapped_windows)
            active = await observe()
            await wait_signals(seen, 1)
            assert seen[0][2] == [ident, 1]
            await let_status(bus, lambda s: s["visible_count"] == 0)
            assert not mapped_windows()
            await asyncio.sleep(.15)
            recovered = await observe()
            assert active > max(idle, recovered)
            print(f"UI switches per 600 ms idle={idle} animated={active} recovered={recovered}")
    asyncio.run(run())


def test_m11_logind_sleep_stops_visible_clock_and_recovers_on_owner_loss(tmp_path):
    class SleepManager(LoginManager):
        @dbus_property(access=PropertyAccess.READ)
        def PreparingForSleep(self) -> "b":
            return self.sleeping

        @dbus_signal()
        def PrepareForSleep(self, sleeping: "b") -> "b":
            self.sleeping = sleeping
            return sleeping

    async def run():
        env = environment(tmp_path, MEMORY + "animation.enabled=false\n")
        session = LoginSession(ROOT + "/session/sleep", env["DISPLAY"], False)
        manager = SleepManager([session], session.path)
        manager.sleeping = True
        other = SleepManager([], session.path)
        other.sleeping = False
        with private_bus(tmp_path, env) as (_, address):
            env["DBUS_SYSTEM_BUS_ADDRESS"] = address
            async with clients(address, count=2) as (provider, unrelated), clients() as (bus,):
                await provide(provider, manager)
                unrelated.export(ROOT, other)
                async with daemon(env, bus) as (_, unique):
                    seen = listen(bus, unique)
                    ident = await send(bus, "Preparing for sleep on startup", timeout=450)
                    await let_status(bus, lambda s: s["visible_count"] == 1)
                    other.PrepareForSleep(False)
                    await asyncio.sleep(.60)
                    assert not seen and mapped_windows()
                    manager.PrepareForSleep(False)
                    await wait_signals(seen, 1)
                    assert seen[0][2] == [ident, 1]

                    manager.PrepareForSleep(True)
                    second = await send(bus, "Owner change during sleep", timeout=450)
                    await let_status(bus, lambda s: s["visible_count"] == 1)
                    await asyncio.sleep(.60)
                    assert len(seen) == 1 and mapped_windows()
                    await provider.release_name(LOGIN)
                    await wait_signals(seen, 2)
                    assert seen[1][2] == [second, 1]

                    renewed = await send(bus, "Valid after provider exits")
                    assert await send(bus, "Replacement after provider exits", replaces=renewed) == renewed
                    await close(bus, renewed)
                    await wait_signals(seen, 3)
                    assert seen[2][2] == [renewed, 3]
    asyncio.run(run())
