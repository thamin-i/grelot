"""Run the pinned mixed workload on an isolated X11 server and session bus.

scripts/linux debian scripts/session --rehearsal
scripts/linux ubuntu scripts/session --rehearsal

Use --full-day with --binary-directory and --control-owner for the installed
candidate. --smoke checks the fixture and never qualifies a candidate.
"""
import argparse
import asyncio
from collections import Counter, defaultdict
from contextlib import contextmanager, suppress
from hashlib import sha256
import json
import math
import os
from pathlib import Path
from random import Random
import re
import subprocess
from tempfile import TemporaryDirectory
import time

from dbus_next import MessageType, Variant
from PIL import Image
from pytest import MonkeyPatch

import test_delivery as wire
import test_control_runtime as controls
from test_audio import audio_server
from test_media import inputs, raw, streams, synth_wav, variant
from test_presentation import listen, send
from test_reload_runtime import snapshot
from test_storage_runtime import committed, db, rows
from test_suppression import acquire, release, state, two_outputs

MIB = 1024 * 1024
WORKLOAD = 1
REPLACEMENTS = 100
BODY = "Synthetic text with UTF-8. Café. مثال. " * 900
MEMORY = 'config.auto_reload=false\nbehavior.pause_on_hover="never"\n'
PERSISTENT = MEMORY + 'pending.persistent=true\npending.recovery="silent"\n'
ROUND_INTERVAL = 15


def emit(event, **fields):
    print(json.dumps({"event": event, **fields}, sort_keys=True), flush=True)


def digest(path):
    with path.open("rb") as stream:
        return sha256(stream.read()).hexdigest()


def read_status(pid):
    fields = ("VmRSS", "VmHWM", "VmPeak", "Threads", "voluntary_ctxt_switches",
              "nonvoluntary_ctxt_switches")
    result = {}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        key, _, value = line.partition(":")
        if key in fields:
            result[key] = int(value.split()[0])
    return result


def processes(pid):
    children = set()
    for path in Path(f"/proc/{pid}/task").glob("*/children"):
        with suppress(FileNotFoundError, ProcessLookupError):
            children.update(map(int, path.read_text().split()))
    return children


def distribution():
    identity = {}
    for line in Path("/etc/os-release").read_text().splitlines():
        key, _, value = line.partition("=")
        identity[key] = value.strip('"')
    target = identity["ID"], identity["VERSION_ID"]
    assert target in {("debian", "13"), ("ubuntu", "26.04")}, "unsupported distribution"
    return "-".join(target)


@contextmanager
def audio_fixture(backend, env_patch, directory):
    # The existing helper owns the isolated server and null sink. Keep the
    # desktop's XDG paths unaffected in the daemon's separate environment.
    with env_patch.context() as audio_patch, audio_server(backend, audio_patch, directory):
        yield os.environ["PULSE_SERVER"], os.environ["PULSE_SINK"]


class Rehearsal:
    def __init__(self, process, unique, senders, config, storage, picture, wave, invalid):
        self.process = process
        self.senders = senders
        self.config = config
        self.storage = storage
        self.hints = {"image-path": variant(picture), "sound-file": variant(wave)}
        self.invalid_inputs = [
            {"image-path": variant(invalid)},
            {"image-path": variant(invalid.with_name("oversized.png"))},
            {"image-path": variant(invalid.parent)},
            {"image-path": Variant("s", "file://unavailable.invalid/icon.png")},
        ]
        self.control = senders[1]
        self.signals = [listen(peer, unique) for peer in senders]
        self.checked = [0 for _ in senders]
        self.live = {}
        self.audit = []
        self.phase = ""
        self.samples = defaultdict(dict)
        self.latencies = defaultdict(lambda: defaultdict(list))
        self.admission = Counter()
        self.bounds = Counter()
        self.children = set()

    async def request(self, method, signature="", *args):
        return controls.result(await controls.control(self.control, method, signature, *args))

    async def point(self, visible=None, waiting=None, *, locked=None):
        def match(values):
            return ((visible is None or values["visible_count"] == visible)
                    and (waiting is None or values["waiting_count"] == waiting)
                    and (locked is None or values["locked"] == locked))
        return (await controls.let_status(self.control, match))[1]

    def elapsed(self, operation, start):
        self.latencies[self.phase][operation].append((time.monotonic() - start) * 1000)

    async def intake(self, sender, summary, *, replaces=0, body="", hints=None):
        start = time.monotonic()
        ident = await send(self.senders[sender], summary, body, replaces=replaces, timeout=0, hints=hints)
        if replaces:
            assert ident == replaces and self.live[ident] == sender
            self.admission["replacement"] += 1
        else:
            assert ident not in self.live
            self.live[ident] = sender
            self.admission["accepted"] += 1
        self.elapsed("notify_reply_ms", start)
        return ident

    async def close(self, ident):
        sender = self.live[ident]
        start = time.monotonic()
        reply = await wire.exchange(self.senders[sender], "CloseNotification", "u", [ident])
        assert reply.message_type == MessageType.METHOD_RETURN
        self.elapsed("close_reply_ms", start)

        async def closed():
            return len(self.signals[sender]) > self.checked[sender]

        await wire.until(closed)
        index = self.checked[sender]
        self.checked[sender] += 1
        assert self.signals[sender][index][2] == [ident, 3]
        assert self.signals[sender][index][1] == self.senders[sender].unique_name
        del self.live[ident]
        self.admission["closed"] += 1
        self.elapsed("close_completion_ms", start)

    async def purge(self):
        started = time.monotonic()
        count, = await self.request("PurgePending", "b", True)
        self.elapsed("purge_completion_ms", started)
        assert count >= 0 and not rows(self.storage)
        return count

    async def set_profile(self, persistent):
        self.config.write_text(PERSISTENT if persistent else MEMORY)
        applied, restart = await self.request("Reload")
        assert "pending.persistent" in applied and not restart
        emit("profile", phase=self.phase, persistent=persistent)

    async def sample(self):
        while True:
            status = read_status(self.process.pid)
            children = processes(self.process.pid)
            self.children.update(children)
            values = {
                "daemon_rss_kib": status["VmRSS"],
                "daemon_hwm_kib": status["VmHWM"],
                "daemon_threads": status["Threads"],
                "daemon_open_fds": len(list(Path(f"/proc/{self.process.pid}/fd").iterdir())),
                "decoder_children": len(children),
                "observed_child_staging_ceiling_bytes": len(children) * 16 * MIB,
                "daemon_context_switches": status["voluntary_ctxt_switches"] + status["nonvoluntary_ctxt_switches"],
            }
            assert len(children) <= 2
            for child in children:
                with suppress(FileNotFoundError, ProcessLookupError):
                    # A child still has the daemon's address space between
                    # fork and exec. Read argv before sampling the decoder.
                    cmdline = Path(f"/proc/{child}/cmdline").read_bytes().split(b"\0")
                    if cmdline[1:] != [b"--decode-media-v1", b""]:
                        continue
                    vm = read_status(child).get("VmPeak")
                    if vm is not None:
                        self.bounds["decoder_vm_peak_kib"] = max(self.bounds["decoder_vm_peak_kib"], vm)
            for field, value in values.items():
                stat = self.samples[self.phase].setdefault(field, {"count": 0, "first": value, "peak": value})
                stat["count"] += 1
                stat["peak"] = max(stat["peak"], value)
                stat["last"] = value
            await asyncio.sleep(.075)

    async def ordinary(self):
        assert not self.live
        start = time.monotonic()
        ident = await self.intake(0, "Synthetic reference")
        await self.point(visible=1)
        if wire.mapped_windows():
            self.elapsed("presentation_confirmed_ms", start)
        else:
            raise AssertionError("presentation acknowledged without an independently visible surface")
        await self.intake(0, "Synthetic replacement", replaces=ident)
        await self.close(ident)
        await self.point(visible=0, waiting=0)

    async def mixed(self):
        current = await self.intake(0, "Burst fixture")
        for number in range(REPLACEMENTS):
            await self.intake(0, "Synthetic update", replaces=current,
                              body=BODY if number % 20 == 0 else "",
                              hints={"value": Variant("i", number)})
        other = await self.intake(1, "Independent client", hints={"image-data": raw(0xDB3209)})
        malformed = await wire.exchange(self.senders[1], "Notify", "s", ["Synthetic invalid signature"])
        assert malformed.message_type == MessageType.ERROR
        assert malformed.error_name == wire.ERR + "InvalidArgs"
        self.admission["malformed_rejected"] += 1
        await self.close(other)
        await self.close(current)

    async def pressure(self):
        await self.set_profile(True)
        try:
            active = await self.intake(0, "Local image and tone", body=BODY, hints=self.hints)
            challenged = [
                await self.intake(1, "Media fallback", body=BODY, hints=hints)
                for hints in self.invalid_inputs
            ]

            await streams(1)
            await committed(self.storage, lambda records: len(records) == len(self.live))

            # X11 I/O is stalled externally. Service replies, including the
            # 100 replacements, must still arrive while the server is grabbed.
            with wire.X11() as display:
                display.grab()
                hold = None
                try:
                    for _ in range(REPLACEMENTS):
                        await self.intake(0, "Stalled presentation update", replaces=active)
                    start = time.monotonic()
                    hold = asyncio.create_task(acquire(self.control, "PRIVATE-rehearsal-hold"))
                    await self.point(locked=True)
                    assert not hold.done() and await state(self.control, "PRIVATE-rehearsal-hold") == "pending"
                    await streams(0)
                    self.elapsed("audio_stop_ms", start)
                finally:
                    display.ungrab()
                if hold is not None:
                    await asyncio.wait_for(hold, 4)
                    self.elapsed("lock_ack_ms", start)
            await self.point(visible=0, locked=True)
            assert not wire.mapped_windows()
            with db(self.storage) as reader:
                reader.execute("BEGIN")
                saved = reader.execute("SELECT COUNT(*) FROM pending").fetchone()[0]
                reply = await controls.control(self.control, "PurgePending", "b", True)
                assert reply.error_name == wire.CONTROL + ".Error.StorageFailed"
                assert reader.execute("SELECT COUNT(*) FROM pending").fetchone()[0] == saved
                self.admission["purge_failed_as_expected"] += 1
            assert await self.purge() == saved
            await release(self.control, "PRIVATE-rehearsal-hold")
            assert (await self.point(locked=False))["pending_count"] == len(self.live)
            await streams(0)
            for ident in [active, *challenged]:
                await self.close(ident)
            await self.purge()
        finally:
            await self.set_profile(False)
        await self.ordinary()

    async def checkpoint(self):
        status = await self.point(visible=0, waiting=0, locked=False)
        assert not self.live and status["pending_count"] == status["retained_count"] == 0
        assert not wire.mapped_windows() and not processes(self.process.pid)
        assert not inputs()
        assert all(len(messages) == checked for messages, checked in zip(self.signals, self.checked))
        metrics = read_status(self.process.pid)
        metrics["fds"] = len(list(Path(f"/proc/{self.process.pid}/fd").iterdir()))
        self.audit.append(metrics)
        emit("recovered", phase=self.phase, live_ids=len(self.live), audio_streams=0,
             waiting_count=status["waiting_count"], children=0, **metrics)

    async def run_phase(self, name, deadline, operation, *, spacing=ROUND_INTERVAL):
        self.phase = name
        before = self.admission.copy()
        emit("phase", name=name)
        rounds = 0
        while rounds == 0 or time.monotonic() + min(7, spacing) < deadline:
            start = time.monotonic()
            await operation()
            rounds += 1
            remaining = min(start + spacing, deadline) - time.monotonic()
            if remaining > 0:
                await asyncio.sleep(remaining)
        await asyncio.sleep(max(0, deadline - time.monotonic()))
        await self.checkpoint()
        emit("phase_complete", name=name, rounds=rounds, outcomes=dict(self.admission - before))

    def totals(self):
        for phase, operations in self.latencies.items():
            for operation, samples in sorted(operations.items()):
                values = sorted(samples)
                def percentile(fraction):
                    return round(values[math.ceil(fraction * len(values)) - 1], 3)
                emit("latency", phase=phase, operation=operation, count=len(values),
                     median=percentile(.5), p95=percentile(.95) if len(values) >= 20 else None,
                     p99=percentile(.99) if len(values) >= 100 else None, maximum=percentile(1))
        for phase, resources in self.samples.items():
            for name, summary in sorted(resources.items()):
                emit("resource", phase=phase, name=name, **summary)
        emit("bounds", **self.bounds)
        assert self.admission["accepted"] == self.admission["closed"]
        emit("traffic", **self.admission)


async def execute(args):
    with TemporaryDirectory(prefix="grelot-rehearsal-") as directory, MonkeyPatch.context() as patch:
        tmp = Path(directory)
        with two_outputs(tmp, patch), audio_fixture(args.audio, patch, tmp / "audio") as (server, sink):
            sound = synth_wav(tmp / "sound.wav", seconds=3, amplitude=12000)
            picture = tmp / "image.png"
            Image.frombytes("RGB", (2048, 1024), Random(18).randbytes(2048 * 1024 * 3)).save(picture, compress_level=0)
            invalid = tmp / "invalid.png"
            invalid.write_bytes(b"synthetic unreadable media")
            with invalid.with_name("oversized.png").open("wb") as stream:
                stream.truncate(8 * MIB + 1)
            config = tmp / "config" / "grelot" / "config.toml"
            config.parent.mkdir(parents=True)
            config.write_text(MEMORY)
            state = tmp / "state"
            env = os.environ | {"XDG_CONFIG_HOME": str(config.parents[1]), "XDG_STATE_HOME": str(state),
                                "PULSE_SERVER": server, "PULSE_SINK": sink,
                                "G_DBUS_DEBUG": "all", "G_MESSAGES_DEBUG": "all"}
            emit("manifest", target=distribution(), mode=args.mode, workload=WORKLOAD, audio=args.audio,
                 revision=args.revision, daemon_sha256=digest(args.binary_directory / "grelot"),
                 control_sha256=digest(args.binary_directory / "grelotctl"),
                 lock_sha256=digest(Path("Cargo.lock")), workload_sha256=digest(Path(__file__)),
                 ordinary_body_bytes=len(BODY.encode()), image_bytes=picture.stat().st_size,
                 wav_bytes=sound.stat().st_size, fixture_seed=18, replacements_per_burst=REPLACEMENTS,
                 clients=2, interval_seconds=ROUND_INTERVAL, display="1920x1080 X11, two i3 outputs")
            async with wire.clients(count=2) as senders, wire.daemon(env, senders[0]) as (process, unique):
                run = Rehearsal(process, unique, senders, config, state / "grelot" / "pending.sqlite3",
                                picture, sound, invalid)
                if args.mode == "smoke":
                    warm, section, final, cycles, spacing = 3, 5, 3, 1, 5
                else:
                    warm, section, final, spacing = 300, 300, 600, ROUND_INTERVAL
                    cycles = 95 if args.mode == "full-day" else 3
                start = time.monotonic()
                offset = warm
                sampler = asyncio.create_task(run.sample())
                try:
                    await run.run_phase("warmup", start + offset, run.ordinary, spacing=spacing)
                    for cycle in range(1, cycles + 1):
                        for part, workload in (("mixed", run.mixed), ("pressure", run.pressure), ("recovery", run.ordinary)):
                            offset += section
                            await run.run_phase(f"{cycle}-{part}", start + offset, workload, spacing=spacing)
                    offset += final
                    await run.run_phase("final-recovery", start + offset, run.ordinary, spacing=spacing)
                    await run.ordinary()
                    await run.checkpoint()
                    run.totals()
                    elapsed = time.monotonic() - start
                    assert elapsed >= offset
                finally:
                    sampler.cancel()
                    with suppress(asyncio.CancelledError):
                        await sampler
            assert process.returncode == 0
            assert not wire.mapped_windows() and not inputs()
            assert all(not Path(f"/proc/{pid}").exists() for pid in run.children)
            emit("complete", mode=args.mode, cycles=cycles, scheduled_seconds=offset,
                 elapsed_seconds=round(elapsed, 3), clean_shutdown=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--smoke", action="store_const", const="smoke", dest="mode")
    mode.add_argument("--full-day", action="store_const", const="full-day", dest="mode")
    parser.set_defaults(mode="rehearsal")
    parser.add_argument("--audio", choices=("pulseaudio", "pipewire"), default="pulseaudio")
    parser.add_argument("--binary-directory", type=Path, default=wire.BIN)
    parser.add_argument("--control-owner", default="grelot_development")
    parser.add_argument("--revision", required=True)
    args = parser.parse_args()
    args.binary_directory = args.binary_directory.resolve()
    if not os.environ.get("GRELOT_M01_ISOLATED"):
        parser.error("run through scripts/session --rehearsal")
    if not re.fullmatch(r"[a-zA-Z_][a-zA-Z_0-9]{0,208}", args.control_owner):
        parser.error("invalid control owner")
    if not re.fullmatch(r"[a-f0-9]{40,64}", args.revision):
        parser.error("a complete source revision is required")
    wire.BIN = controls.BIN = args.binary_directory
    wire.CONTROL = controls.CONTROL = f"io.github.{args.control_owner}.Grelot.Control1"
    wire.CONTROL_PATH = controls.CONTROL_PATH = "/" + wire.CONTROL.replace(".", "/")
    try:
        asyncio.run(execute(args))
    except Exception as error:
        # Keep arbitrary resolver, D-Bus and application exception text out
        # of qualification output. A failing run is never counted.
        frame = error.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        emit("failure", category=type(error).__name__, check=frame.tb_frame.f_code.co_name,
             line=frame.tb_lineno)
        raise SystemExit(1) from None


if __name__ == "__main__":
    main()
