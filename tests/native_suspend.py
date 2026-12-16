"""Measure notification visible time across actual sleep on a disposable i3 guest."""

import argparse
import asyncio
from contextlib import suppress
import json
import os
import re
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from dbus_next import BusType, Message, MessageType
from dbus_next.aio import MessageBus

SERVICE = "org.freedesktop.Notifications"
PATH = "/org/freedesktop/Notifications"
TIMEOUT_MS = 5000
MATCH = (
    "type='signal',interface='org.freedesktop.Notifications',"
    "member='NotificationClosed',path='/org/freedesktop/Notifications'"
)


def boottime():
    return time.clock_gettime(time.CLOCK_BOOTTIME)


async def request(bus, destination, path, interface, member, signature="", body=None):
    reply = await asyncio.wait_for(bus.call(Message(
        destination=destination, path=path, interface=interface, member=member,
        signature=signature, body=body or [],
    )), 5)
    assert reply.message_type == MessageType.METHOD_RETURN, reply.error_name
    return reply.body


def visible_toast():
    windows = subprocess.run(
        ["xdotool", "search", "--onlyvisible", "--name", "^Grelot$"],
        capture_output=True, timeout=3,
    )
    return windows.returncode == 0 and bool(windows.stdout.strip())


async def desktop_call(bus, method, signature="", body=None):
    return await request(bus, SERVICE, PATH, SERVICE, method, signature, body)


async def wait_until(predicate):
    deadline = time.monotonic() + 5
    while not predicate():
        assert time.monotonic() < deadline, "toast never mapped"
        await asyncio.sleep(.035)


async def verify(binary, test_clock, rtc_device):
    with TemporaryDirectory(prefix="grelot-native-suspend-") as directory:
        root = Path(directory)
        config = root / "config" / "grelot" / "config.toml"
        config.parent.mkdir(parents=True)
        config.write_text('behavior.pause_on_hover="never"\nanimation.enabled=false\n')
        env = os.environ | {"XDG_CONFIG_HOME": str(config.parents[1]),
                            "XDG_STATE_HOME": str(root / "state")}
        bus = await MessageBus().connect()
        system = await MessageBus(bus_type=BusType.SYSTEM).connect()
        messages = asyncio.Queue()
        sleep_signals = []

        def observe(message):
            if (message.message_type == MessageType.SIGNAL and message.interface == SERVICE
                    and message.member == "NotificationClosed"):
                messages.put_nowait((time.monotonic(), message.body))

        def sleep_event(message):
            if (message.message_type == MessageType.SIGNAL and message.interface == "org.freedesktop.login1.Manager"
                    and message.member == "PrepareForSleep"):
                sleep_signals.append((message.body[0], boottime(), time.monotonic()))

        bus.add_message_handler(observe)
        system.add_message_handler(sleep_event)
        daemon = None
        try:
            dbus_service = "org.freedesktop.DBus"
            dbus_path = "/org/freedesktop/DBus"
            assert await request(bus, dbus_service, dbus_path, dbus_service, "NameHasOwner", "s", [SERVICE]) == [False]
            await request(bus, dbus_service, dbus_path, dbus_service, "AddMatch", "s", [MATCH])
            await request(system, dbus_service, dbus_path, dbus_service, "AddMatch", "s", [
                "type='signal',sender='org.freedesktop.login1',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
            ])
            daemon = await asyncio.create_subprocess_exec(binary, env=env, stdout=subprocess.PIPE,
                                                          stderr=subprocess.PIPE)
            for _ in range(100):
                owners = await request(bus, dbus_service, dbus_path, dbus_service, "NameHasOwner", "s", [SERVICE])
                if owners == [True]:
                    break
                assert daemon.returncode is None
                await asyncio.sleep(.05)
            else:
                raise AssertionError("notification service unavailable")

            ident, = await desktop_call(bus, "Notify", "susssasa{sv}i", [
                "Sleep qualification fixture", 0, "", "Synthetic deadline", "", [], {}, TIMEOUT_MS,
            ])
            await wait_until(visible_toast)
            mapped_at = time.monotonic()
            await asyncio.sleep(.55)
            if test_clock:
                clock_code = (
                    "import time; start=time.monotonic(); wall=time.time(); "
                    "time.clock_settime(time.CLOCK_REALTIME,wall+120); "
                    "time.sleep(0.5); "
                    "time.clock_settime(time.CLOCK_REALTIME,wall+(time.monotonic()-start))"
                )
                clock = await asyncio.create_subprocess_exec("sudo", "-n", "/usr/bin/python3", "-c", clock_code)
                assert await clock.wait() == 0
            if rtc_device:
                alarm = await asyncio.create_subprocess_exec(
                    "sudo", "-n", "rtcwake", "-d", rtc_device, "-m", "no", "-s", "10",
                )
                assert await alarm.wait() == 0, "could not arm the fixture RTC"
            before_sleep = boottime()
            sleep = await asyncio.create_subprocess_exec(
                "busctl", "--system", "call", "org.freedesktop.login1", "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager", "Suspend", "b", "false",
            )
            assert await sleep.wait() == 0

            while not sleep_signals or sleep_signals[-1][0]:
                assert boottime() - before_sleep < 45, "no complete logind suspend/resume sequence"
                await asyncio.sleep(.025)
            assert [signal[0] for signal in sleep_signals] == [True, False]
            (_, entered_boot, entered_mono), (_, resumed_boot, resumed_mono) = sleep_signals
            suspended = resumed_boot - entered_boot
            monotonic_gap = resumed_mono - entered_mono
            print(json.dumps({"event": "native-suspend-observed", "elapsed_boottime": round(suspended, 3),
                              "elapsed_monotonic": round(monotonic_gap, 3),
                              "expired_before_resume": not messages.empty()}))
            assert suspended >= TIMEOUT_MS / 1000, "observed sleep shorter than the toast timeout"
            assert messages.empty() and visible_toast(), "deadline consumed while asleep"
            ended, event = await asyncio.wait_for(messages.get(), 7)
            assert event == [ident, 1]
            displayed = (entered_mono - mapped_at) + (ended - resumed_mono)
            assert displayed >= TIMEOUT_MS / 1000 - .45, "visible time shortened"
            assert displayed < TIMEOUT_MS / 1000 + 1.5, "visible expiry did not resume"
            await asyncio.sleep(.25)
            assert messages.empty() and not visible_toast()
            print(json.dumps({"event": "native-suspend-pass", "suspended_seconds": round(suspended, 3),
                              "visible_seconds": round(displayed, 3), "logind": [True, False],
                              "realtime_adjustment": test_clock}))
        finally:
            bus.disconnect()
            system.disconnect()
            if daemon is not None:
                if daemon.returncode is None:
                    with suppress(ProcessLookupError):
                        daemon.terminate()
                stdout, stderr = await asyncio.wait_for(daemon.communicate(), 8)
                assert daemon.returncode == 0 and not stdout and b"PRIVATE" not in stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--adjust-realtime", action="store_true")
    parser.add_argument("--rtc-device", help="arm a ten-second guest hardware wake alarm")
    args = parser.parse_args()
    if os.environ.get("GRELOT_M11_DISPOSABLE_GUEST") != "1":
        parser.error("requires an explicitly designated disposable graphical guest")
    if os.environ.get("XDG_SESSION_TYPE") != "x11" or not os.environ.get("I3SOCK"):
        parser.error("run inside the guest's native i3 graphical session")
    if args.rtc_device and not re.fullmatch(r"rtc[0-9]+", args.rtc_device):
        parser.error("expected a guest RTC name such as rtc0")
    asyncio.run(verify(args.binary.resolve(), args.adjust_realtime, args.rtc_device))


if __name__ == "__main__":
    main()
