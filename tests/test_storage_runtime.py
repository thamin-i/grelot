"""M08 qualification against X11, the bus, and a separate SQLite connection."""
import asyncio
from contextlib import closing, contextmanager
import os
from pathlib import Path
import pty
import select
import sqlite3
import stat
import subprocess as sp

from dbus_next import MessageType, Variant
import pytest

from conftest import wait_for
from test_control_runtime import click_dismiss_all, control, ctl, denied, let_status, named, result, target
from test_delivery import BIN, CONTROL, X11, clients, daemon, environment, exchange, private_bus, until
from test_presentation import click, listen, rectangle, send, wait_signals


def profile(tmp, *, enabled=True, mode="silent", extra="", fallback=False):
    env = environment(tmp, f"""
animation.enabled = false
pending.persistent = {str(enabled).lower()}
pending.recovery = "{mode}"
{extra}
""")
    if fallback:
        home = tmp / "home"
        home.mkdir()
        env["HOME"] = str(home)
        env["XDG_STATE_HOME"] = "relative-is-ignored"
        root = home / ".local/state"
    else:
        root = tmp / "state"
        env["XDG_STATE_HOME"] = str(root)
    return env, root / "grelot/pending.sqlite3"


@contextmanager
def db(path, *, timeout=.2):
    with closing(sqlite3.connect(path.as_uri() + "?mode=rw", uri=True, timeout=timeout)) as conn:
        with conn:
            yield conn


def rows(path):
    if not path.exists():
        return []
    with db(path) as conn:
        return conn.execute(
            "SELECT row_id, app, summary, body, original_timestamp, urgency, category "
            "FROM pending ORDER BY row_id"
        ).fetchall()


async def committed(path, predicate):
    async def current():
        try:
            records = rows(path)
            return (records,) if predicate(records) else None
        except sqlite3.OperationalError:
            return None

    return (await until(current))[0]


async def initialized(path):
    def ready(records):
        return path.exists() and not records
    await committed(path, ready)


async def close_note(bus, note):
    assert result(await exchange(bus, "CloseNotification", "u", [note])) == []


async def seed(bus, env, path, total, critical=0):
    async with daemon(env, bus):
        for index in range(total):
            urgency = Variant("y", 2 if index < critical else 1)
            await send(bus, f"Sample {index:02}", "https://visible.example/fixture",
                       hints={"urgency": urgency}, actions=["PRIVATE_ACTION", "PRIVATE_LABEL"])
    assert len(rows(path)) == total


def assert_private(path):
    assert path.stat().st_uid == os.getuid()
    assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert path.parent.stat().st_uid == os.getuid()
    assert stat.S_IMODE(path.parent.stat().st_mode) == 0o700


def test_m08_defaults_xdg_and_fallback(tmp_path):
    async def run():
        memory, path = profile(tmp_path / "memory", enabled=False)
        persistent, fallback = profile(tmp_path / "fallback", fallback=True)
        async with clients() as (bus,):
            for _ in range(2):
                async with daemon(memory, bus):
                    _, snapshot = await let_status(bus, lambda s: s["pending_count"] == 0)
                    assert snapshot["visible_count"] == 0
                    await send(bus, "Memory only")
                    assert result(await control(bus, "PurgePending", "b", True)) == [0]
                    assert not path.parent.exists()
            async with daemon(persistent, bus):
                await initialized(fallback)
                await send(bus, "Saved")
                await committed(fallback, lambda saved: len(saved) == 1)
                assert_private(fallback)
                with db(fallback) as conn:
                    assert conn.execute("PRAGMA journal_mode").fetchone() == ("delete",)
                    assert conn.execute("PRAGMA user_version").fetchone() == (1,)
                    assert conn.execute("SELECT name FROM sqlite_schema").fetchall() == [("pending",)]
                    columns = [row[1] for row in conn.execute("PRAGMA table_info(pending)")]
                    assert columns == ["row_id", "app", "summary", "body", "original_timestamp", "urgency", "category"]
    asyncio.run(run())


def test_m08_projection_latest_transient_and_tagged_lifetimes(tmp_path):
    async def run():
        env, path = profile(tmp_path)
        async with clients(count=2) as (bus, unrelated):
            async with daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                bad = listen(unrelated, unique)
                body = "2 < 3 & other; https://visible.example/example"
                identical = [await send(bus, "Same", body) for _ in range(2)]
                saved = await committed(path, lambda values: len(values) == 2)
                assert saved[0][0] != saved[1][0]
                assert saved[0][1:4] == saved[1][1:4] and saved[0][3] == body
                assert saved[0][5:] == saved[1][5:]
                assert_private(path)
                await close_note(bus, identical[1])

                hints = {"category": Variant("s", "fixture"), "urgency": Variant("y", 2),
                         "desktop-entry": Variant("s", "PRIVATE_DESKTOP"),
                         "image-path": Variant("s", "/nonexistent/PRIVATE_IMAGE"),
                         "sound-file": Variant("s", "/nonexistent/PRIVATE_SOUND")}
                markup = '<b>One</b> <a href="https://hidden.example/PRIVATE_TARGET">Shown</a>'
                merged = await send(bus, "Valid", markup, replaces=identical[0],
                                    hints=hints, actions=["PRIVATE_KEY", "PRIVATE_LABEL"])
                assert merged == identical[0]
                saved = await committed(path, lambda values: len(values) == 1 and values[0][2] == "Valid")
                current = saved[0]
                assert current[1:4] == ("Fixture", "Valid", "One Shown")
                assert current[5:] == (2, "fixture")
                refused = await exchange(unrelated, "Notify", "susssasa{sv}i",
                    ["Private fixture", merged, "", "Rejected", "<b>broken", [], {}, 0])
                assert refused.message_type == MessageType.ERROR
                assert rows(path) == saved
                await send(bus, "Malformed", '<b><a href="https://PRIVATE_BAD">Secret', hints=hints, replaces=merged)
                after = await committed(path, lambda values: values[0][2] == "Malformed")
                assert after[0] == current[:2] + ("Malformed", "") + current[4:]

                transient = {"transient": Variant("b", True), "resident": Variant("b", True)}
                await send(bus, "Transient replacement", replaces=merged, hints=transient)
                await send(bus, "Transient first send", hints=transient)
                await committed(path, lambda values: not values)

                tagged = []
                for summary in ["Tagged first", "Tagged second", "Tagged final"]:
                    tagged.append(await send(bus, summary, hints={"x-dunst-stack-tag": Variant("s", "PRIVATE_TAG")}))
                    await committed(path, lambda values: len(values) == 1 and values[0][2] == summary)
                assert len(set(tagged)) == 3
                await wait_signals(seen, 3)
                assert [signal[2] for signal in seen] == [
                    [identical[1], 3], [tagged[0], 4], [tagged[1], 4]]
                assert not bad
                assert b"PRIVATE" not in path.read_bytes()
            async with daemon(env, bus):
                await let_status(bus, lambda s: s["pending_count"] == 1)
                assert [r[2] for r in rows(path)] == ["Tagged final"]

    asyncio.run(run())


@pytest.mark.parametrize("mode,limit", [
    ("summary", 5), ("silent", 5), ("replay-critical", 5), ("replay-critical", 1)
])
def test_m08_all_recovery_views_and_purge(tmp_path, mode, limit):
    async def run():
        env, path = profile(tmp_path, mode=mode, extra=f"behavior.max_visible = {limit}")
        async with clients() as (bus,):
            async with daemon(env, bus):
                await initialized(path)
                # Empty recovery never makes an auxiliary window.
                assert not named("Grelot recovery") and not named("Grelot recovered critical")
            await seed(bus, env, path, 12, 2)
            before = rows(path)
            async with daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                await let_status(bus, lambda s: s["pending_count"] == 12)
                if mode == "summary":
                    first, = wait_for(lambda: named("Grelot recovery"))
                    _, _, w, _ = rectangle(first)
                    click(first, w * 3 // 4, 70)
                    wait_for(lambda: not named("Grelot recovery"))
                    assert not named("Grelot Pending")
                    assert rows(path) == before
                elif mode == "replay-critical":
                    # X11 maps replay cards one at a time. The first map is not a barrier.
                    wait_for(lambda: len(named("Grelot recovered critical")) == min(limit, 2))
                    assert not named("Grelot recovery")
                else:
                    assert not named("Grelot recovery") and not named("Grelot recovered critical")
                assert not seen
            async with daemon(env, bus) as (_, unique):
                again = listen(bus, unique)
                await let_status(bus, lambda s: s["pending_count"] == 12)
                if mode == "summary":
                    window, = wait_for(lambda: named("Grelot recovery"))
                    click(window, 35, 70)
                else:
                    assert result(await control(bus, "OpenPending")) == []
                wait_for(lambda: named("Grelot Pending"))
                live = await send(bus, "Live after restart")
                await committed(path, lambda saved: len(saved) == 13)
                assert result(await control(bus, "PurgePending", "b", True)) == [13]
                assert not named("Grelot recovery") and not named("Grelot recovered critical")
                assert rows(path) == [] and not again
                await let_status(bus, lambda s: s["pending_count"] == 1)
                assert await send(bus, "Eligible after purge", replaces=live) == live
                await committed(path, lambda saved: [r[2] for r in saved] == ["Eligible after purge"])
            async with daemon(env, bus):
                await let_status(bus, lambda s: s["pending_count"] == 1)
                assert [r[2] for r in rows(path)] == ["Eligible after purge"]
    asyncio.run(run())


def test_m08_replay_dismissal_mixed_with_waiting_visible_and_retained(tmp_path):
    async def run():
        env, path = profile(tmp_path, mode="replay-critical",
                            extra="behavior.max_visible=1\nbehavior.default_timeout_ms=200")
        async with clients() as (bus,):
            await seed(bus, env, path, 2, 1)
            async with daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                await let_status(bus, lambda s: s["pending_count"] == 2)
                replay, = wait_for(lambda: named("Grelot recovered critical"))
                click(replay, 20, 20, button=3)
                await committed(path, lambda saved: [r[2] for r in saved] == ["Sample 01"])
                assert not seen
                wait_for(lambda: not named("Grelot recovered critical"))
                retained = await send(bus, "Retained body", timeout=-1)
                await let_status(bus, lambda s: s["retained_count"] == 1)
                visible = await send(bus, "Visible")
                waiting = await send(bus, "Waiting")
                await let_status(bus, lambda s: s["pending_count"] == 4 and s["waiting_count"] == 1)
                assert result(await control(bus, "OpenPending")) == []
                wait_for(lambda: named("Grelot Pending"))
                assert result(await control(bus, "Dismiss", "a{sv}", target(id=visible))) == []
                await wait_signals(seen, 1)
                assert seen[0][2] == [visible, 2]
                await committed(path, lambda values: {r[2] for r in values} ==
                                {"Sample 01", "Retained body", "Waiting"})
                assert not any(m[2][0] in [waiting, retained] for m in seen)
    asyncio.run(run())


def interactive(env, reply):
    master, slave = pty.openpty()
    try:
        process = sp.Popen([BIN / "grelotctl", "pending", "purge"], env=env,
                           stdout=sp.PIPE, stderr=slave, stdin=slave)
        try:
            assert select.select([master], [], [], 3)[0]
            assert b"Purge saved notifications?" in os.read(master, 2048)
            os.write(master, reply)
            out, _ = process.communicate(timeout=4)
            return process.returncode, out
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
    finally:
        os.close(slave)
        os.close(master)


def test_m08_confirmed_purge_disabled_and_invalid_config(tmp_path):
    async def run():
        env, path = profile(tmp_path)
        config = Path(env["XDG_CONFIG_HOME"]) / "grelot/config.toml"
        async with clients() as (bus,):
            await seed(bus, env, path, 2)
            before = rows(path)
            # Builtin defaults would remove the expired record if fallback
            # provenance accidentally authorized retention.
            with db(path) as conn:
                conn.execute("UPDATE pending SET original_timestamp=1")
            for text in [None, "pending.persistent = nope"]:
                if text is None:
                    config.unlink()
                else:
                    config.write_text(text)
                async with daemon(env, bus):
                    await let_status(bus, lambda s: s["pending_count"] == 0)
                    assert len(rows(path)) == len(before)
            config.write_text("pending.max_age_hours=0\npending.max_saved_items=0\n")
            async with daemon(env, bus):
                denied(await control(bus, "PurgePending", "b", False), CONTROL + ".Error.ConfirmationRequired")
                assert (await ctl("pending", "purge", "--json", env=env))[0] == 7
                assert (await ctl("pending", "purge", env=env))[0] == 7
                assert await asyncio.to_thread(interactive, env, b"n\n") == (7, b"")
                assert await asyncio.to_thread(interactive, env, b"\x04") == (7, b"")
                assert len(rows(path)) == 2
                assert await asyncio.to_thread(interactive, env, b"yes\n") == (0, b"2\n")
                assert rows(path) == []
                assert await ctl("pending", "purge", "--yes", env=env) == (0, b"0\n", b"")
    asyncio.run(run())


def test_m08_ordered_cutoff_failed_commit_and_later_replace(tmp_path):
    async def run():
        env, path = profile(tmp_path)
        async with clients(count=2) as (bus, control_bus):
            async with daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                first = await send(bus, "Before cutoff")
                await committed(path, lambda values: len(values) == 1)
                # A reader lets the writer produce a rollback journal and then
                # blocks its commit. Inspect permission while it exists.
                journal = path.with_name("pending.sqlite3-journal")
                with db(path) as blocker:
                    blocker.execute("BEGIN")
                    blocker.execute("SELECT count(*) FROM pending").fetchone()
                    failure = asyncio.create_task(control(control_bus, "PurgePending", "b", True))
                    async def journal_created():
                        return journal.exists()
                    await until(journal_created)
                    assert_private(journal)
                    denied(await failure, CONTROL + ".Error.StorageFailed")
                assert len(rows(path)) == 1

                with db(path) as blocker:
                    blocker.execute("BEGIN")
                    blocker.execute("SELECT count(*) FROM pending").fetchone()
                    assert await send(bus, "In flight", replaces=first) == first
                    await until(journal_created)
                    flight = await send(bus, "Queued before")
                    purging = asyncio.create_task(control(control_bus, "PurgePending", "b", True))
                    await asyncio.sleep(.15)
                    assert not purging.done()
                    assert await send(bus, "After cutoff", replaces=first) == first
                assert result(await purging) == [2]
                await committed(path, lambda values: [r[2] for r in values] == ["After cutoff"])
                assert not seen
                await close_note(bus, flight)
                await wait_signals(seen, 1)
                assert seen[0][2] == [flight, 3]
            async with daemon(env, bus):
                await let_status(bus, lambda s: s["pending_count"] == 1)
                assert [r[2] for r in rows(path)] == ["After cutoff"]
    asyncio.run(run())


def test_m08_interruption_before_commit_and_after_commit_before_reply(tmp_path):
    async def run():
        env, path = profile(tmp_path, mode="summary")
        async with clients(count=2) as (bus, control_bus):
            await seed(bus, env, path, 1)
            journal = path.with_name("pending.sqlite3-journal")
            async with daemon(env, bus) as (process, _):
                wait_for(lambda: named("Grelot recovery"))
                with db(path) as blocker:
                    blocker.execute("BEGIN")
                    blocker.execute("SELECT count(*) FROM pending").fetchone()
                    purging = asyncio.create_task(ctl("pending", "purge", "--yes", env=env))
                    async def in_transaction():
                        return journal.exists()
                    await until(in_transaction)
                    process.kill()
                    await process.wait()
                    assert (await purging)[0] == 9
            assert len(rows(path)) == 1
            async with daemon(env, bus) as (process, _):
                wait_for(lambda: named("Grelot recovery"))
                assert result(await control(bus, "OpenPending")) == []
                with X11() as display:
                    display.grab()
                    try:
                        purging = asyncio.create_task(ctl("pending", "purge", "--yes", env=env))
                        await committed(path, lambda values: not values)
                        assert not purging.done()
                        await let_status(control_bus, lambda s: s["pending_count"] == 0)
                        process.kill()
                        await process.wait()
                        assert (await purging)[0] == 9
                    finally:
                        display.ungrab()
            async with daemon(env, bus):
                await let_status(bus, lambda s: s["pending_count"] == 0)
                assert rows(path) == [] and not named("Grelot recovery")
    asyncio.run(run())


@pytest.mark.parametrize("damage", ["future", "corrupt", "symlink", "insecure-mode", "wal", "wrong-schema"])
def test_m08_unsafe_database_preserved_and_live_delivery_survives(tmp_path, damage):
    async def run():
        env, path = profile(tmp_path)
        async with clients() as (bus,):
            await seed(bus, env, path, 1)
            original = path.read_bytes()
            if damage == "future":
                with db(path) as conn:
                    conn.execute("PRAGMA user_version=9")
            elif damage == "corrupt":
                path.write_bytes(b"synthetic invalid sqlite header")
            elif damage == "symlink":
                other = path.with_suffix(".elsewhere")
                path.rename(other)
                path.symlink_to(other)
            elif damage == "insecure-mode":
                path.chmod(0o644)
            elif damage == "wal":
                sidecar = path.with_name("pending.sqlite3-wal")
                sidecar.write_bytes(b"synthetic foreign journal")
                sidecar.chmod(0o600)
            elif damage == "wrong-schema":
                with db(path) as conn:
                    conn.execute("CREATE TABLE unrelated (data TEXT)")
            incompatible = path.read_bytes()
            async with daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                live = await send(bus, "PRIVATE_DELIVERY_OK")
                await let_status(bus, lambda s: s["visible_count"] == 1)
                denied(await control(bus, "PurgePending", "b", True), CONTROL + ".Error.StorageFailed")
                await close_note(bus, live)
                await wait_signals(seen, 1)
                assert seen[0][2] == [live, 3]
            assert path.read_bytes() == incompatible
            if damage == "symlink":
                assert path.is_symlink() and other.read_bytes() == incompatible
                path.unlink()
            if damage == "wal":
                assert sidecar.read_bytes() == b"synthetic foreign journal"
                sidecar.unlink()
            path.write_bytes(original)
            path.chmod(0o600)
            async with daemon(env, bus):
                await let_status(bus, lambda s: s["pending_count"] == 1)
                assert result(await control(bus, "PurgePending", "b", True)) == [1]
    asyncio.run(run())


@pytest.mark.parametrize("mode", ["summary", "replay-critical"])
def test_m08_startup_lock_suppresses_recovery_views(tmp_path, mode):
    async def run():
        env, path = profile(tmp_path, mode=mode)
        async with clients() as (bus,):
            await seed(bus, env, path, 2, 1)
        return env
    env = asyncio.run(run())
    case = "runtime::service::tests::saved_recovery_stays_hidden_during_startup_lock"
    probe = sp.run(["cargo", "test", "--locked", "-p", "grelot", "--lib", "--",
                    "--ignored", "--exact", case, "--nocapture"],
                   env=env, capture_output=True, text=True, timeout=22)
    assert probe.returncode == 0, probe.stdout + probe.stderr
    assert "recovery views stayed hidden through unlock" in probe.stdout


def test_m08_recovery_across_disposable_session_buses(tmp_path):
    async def run():
        env, path = profile(tmp_path)
        first = tmp_path / "session-first"
        second = tmp_path / "session-second"
        first.mkdir()
        second.mkdir()
        with private_bus(first, env) as (_, address):
            first_env = env | {"DBUS_SESSION_BUS_ADDRESS": address}
            async with clients(address) as (bus,):
                await seed(bus, first_env, path, 4, 1)
        committed_before = rows(path)
        with private_bus(second, env) as (_, address):
            second_env = env | {"DBUS_SESSION_BUS_ADDRESS": address}
            async with clients(address) as (bus,), daemon(second_env, bus):
                await let_status(bus, lambda s: s["pending_count"] == 4)
                assert rows(path) == committed_before
                assert (await exchange(bus, "CloseNotification", "u", [1])).message_type == MessageType.ERROR
                assert result(await control(bus, "PurgePending", "b", True)) == [4]
        assert rows(path) == []
    asyncio.run(run())

def test_m08_competing_daemon_cannot_apply_retention(tmp_path):
    async def run():
        env, path = profile(tmp_path)
        contender, _ = profile(tmp_path / "contender", extra="pending.max_saved_items=1")
        contender["XDG_STATE_HOME"] = env["XDG_STATE_HOME"]
        async with clients() as (bus,), daemon(env, bus):
            await send(bus, "First stays")
            await send(bus, "Second stays")
            before = await committed(path, lambda values: len(values) == 2)
            result_ = await asyncio.to_thread(sp.run, [BIN / "grelot"], env=contender,
                                              capture_output=True, timeout=5)
            assert result_.returncode != 0
            assert rows(path) == before
    asyncio.run(run())

def test_m08_pending_bulk_dismisses_recovered_rows_and_live_ids(tmp_path):
    async def run():
        env, path = profile(tmp_path)
        async with clients() as (bus,):
            await seed(bus, env, path, 2)
            async with daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                await let_status(bus, lambda s: s["pending_count"] == 2)
                live = await send(bus, "Visible live")
                await committed(path, lambda values: len(values) == 3)
                assert result(await control(bus, "OpenPending")) == []
                panel, = wait_for(lambda: named("Grelot Pending"))
                click_dismiss_all(panel)
                await let_status(bus, lambda s: s["pending_open"] and s["pending_count"] == 0)
                await wait_signals(seen, 1)
                assert [event[2] for event in seen] == [[live, 2]]
                assert rows(path) == []
            async with daemon(env, bus):
                await let_status(bus, lambda s: s["pending_count"] == 0)
                assert rows(path) == []
    asyncio.run(run())
