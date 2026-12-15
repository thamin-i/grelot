#!/usr/bin/env python3
"""Run i3lock in the foreground with a recoverable Grelot notification hold."""
import os
import re
import secrets
import subprocess
import sys
import threading
import time
from queue import Empty, Queue

# GDBus tracing can print the bodies of authorized calls.
os.environ.pop("G_DBUS_DEBUG", None)
os.environ.pop("G_MESSAGES_DEBUG", None)

try:
    from gi.repository import Gio, GLib
except ImportError:
    Gio = GLib = None

STANDARD = "org.freedesktop.Notifications"
BUS = "org.freedesktop.DBus"
WAIT = 1.2
LOCK_CALL = 0.55


def report(message):
    print(f"grelot-lock: {message}", file=sys.stderr)


def remaining(deadline):
    milliseconds = int((deadline - time.monotonic()) * 1000)
    if milliseconds <= 0:
        raise TimeoutError
    return milliseconds


def call(bus, destination, path, interface, method, signature, args, reply, deadline):
    return bus.call_sync(
        destination, path, interface, method, GLib.Variant(signature, args),
        GLib.VariantType.new(reply), Gio.DBusCallFlags.NO_AUTO_START, remaining(deadline),
        None,
    ).unpack()


class Lease:
    def __init__(self, bus, interface, owner):
        self.bus = bus
        self.interface = interface
        self.path = "/" + interface.replace(".", "/")
        self.owner = owner
        self.id = secrets.token_hex(16)

    @staticmethod
    def name_owner(bus, name, deadline):
        owner, = call(bus, BUS, "/org/freedesktop/DBus", BUS, "GetNameOwner",
                      "(s)", (name,), "(s)", deadline)
        if not Gio.dbus_is_unique_name(owner):
            raise ValueError
        return owner

    def verified(self, deadline):
        return all(
            self.name_owner(self.bus, name, deadline) == self.owner
            for name in (STANDARD, self.interface, STANDARD, self.interface)
        )

    def operation(self, method, output, deadline):
        return call(self.bus, self.owner, self.path, self.interface, method, "(s)",
                    (self.id,), output, deadline)

    def check(self, deadline):
        if not self.verified(deadline):
            raise ValueError
        state, = self.operation("CheckHold", "(s)", deadline)
        return state


def acquire(result, deadline):
    lease = None
    confirmed = False
    try:
        if Gio is None:
            return
        owner = os.environ.get("GRELOT_CONTROL_OWNER", "grelot_development")
        if not re.fullmatch(r"[a-zA-Z_][a-zA-Z_0-9]{0,208}", owner):
            return
        interface = f"io.github.{owner}.Grelot.Control1"
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        daemon = Lease.name_owner(bus, interface, deadline)
        candidate = Lease(bus, interface, daemon)
        if not candidate.verified(deadline):
            return
        remaining(deadline)
        lease = candidate
        try:
            reply_deadline = min(deadline, time.monotonic() + LOCK_CALL)
            returned, = lease.operation("LockWithId", "(s)", reply_deadline)
            confirmed = returned == lease.id
        except GLib.Error as issue:
            remote = Gio.DBusError.get_remote_error(issue)
            if remote is not None and remote not in (
                "org.freedesktop.DBus.Error.NoReply",
                "org.freedesktop.DBus.Error.Timeout",
                "org.freedesktop.DBus.Error.Disconnected",
            ):
                # A definite rejection does not authorize releasing an
                # identifier already in use by a different caller.
                lease = None
                return
        if not confirmed:
            confirmed = lease.check(deadline) == "active"
    except (TimeoutError, ValueError):
        pass
    except Exception:
        # Never pass a native error or an identifier into diagnostics.
        pass
    finally:
        result.put((lease, confirmed))


def unlock(lease):
    deadline = time.monotonic() + WAIT
    try:
        while lease.check(deadline) != "active":
            # Pending and absent cannot settle a dispatched acquisition.
            time.sleep(min(0.06, remaining(deadline) / 1000))
        if not lease.verified(deadline):
            raise ValueError
        lease.operation("Unlock", "()", deadline)
    except Exception:
        report("Could not confirm release of the notification hold.")


def main():
    if len(sys.argv) != 1:
        report("Run this example without arguments.")
        return 2
    waiting = Queue(maxsize=1)
    deadline = time.monotonic() + WAIT
    worker = threading.Thread(target=acquire, args=(waiting, deadline), daemon=True)
    worker.start()
    lease = None
    try:
        lease, confirmed = waiting.get(timeout=WAIT)
        received = True
    except Empty:
        confirmed = received = False
    if not confirmed:
        report("Notification suppression is unconfirmed. Starting the locker.")
    try:
        outcome = subprocess.run(["i3lock", "--nofork"], check=False).returncode
    except OSError:
        report("Could not start i3lock.")
        return 1
    if outcome != 0:
        report("The locker did not confirm a successful unlock.")
        return outcome if outcome > 0 else 128 - outcome
    if not received:
        try:
            lease, _ = waiting.get(timeout=0.25)
        except Empty:
            report("The notification hold outcome is unresolved.")
    if lease is not None:
        unlock(lease)
    return 0


if __name__ == "__main__":
    sys.exit(main())
