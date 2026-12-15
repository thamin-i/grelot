"""Independent wire expectations. Separate peers inject one fault at a time."""
import asyncio
from dbus_next import Message, MessageType
from dbus_next.aio import MessageBus
import pytest
from conftest import probe


async def check(fault):
    a, b = await asyncio.gather(MessageBus().connect(), MessageBus().connect())
    assert a.unique_name != b.unique_name
    args = [b.unique_name if fault == "destination" else fault]
    child = await asyncio.create_subprocess_exec(probe("wire"), *args, stdout=asyncio.subprocess.PIPE)
    try:
        service = (await child.stdout.readline()).decode().strip()
        assert service.startswith(":")
        messages = [[], []]
        def capture(log):
            def receive(m):
                if m.sender == service:
                    log.append(m)
            return receive
        for client, seen in zip((a, b), messages):
            client.add_message_handler(capture(seen))

        async def call(member, bus=a):
            msg = Message(destination=service, path="/test/Probe", interface="test.Probe", member=member)
            reply = await bus.call(msg)
            assert reply.reply_serial == msg.serial and reply.sender == service
            assert reply.destination == bus.unique_name
            return reply

        error = await call("Missing")
        assert error.message_type == MessageType.ERROR and error.error_name == "test.Probe.Missing"
        assert error.signature == "" and error.body == [], "nonempty error"
        assert (await call("Count")).body == [1]
        assert (await call("Emit")).message_type == MessageType.METHOD_RETURN
        # A reply on each connection fences all earlier output from this peer.
        assert (await call("Count", b)).body == [1]
        assert (await call("Purge")).message_type == MessageType.METHOD_RETURN
        assert (await call("Count")).body == [0], "stale row"
        signals = [[(m.destination, m.signature, m.body) for m in log
                    if m.message_type == MessageType.SIGNAL and m.member == "Event"] for log in messages]
        assert signals == [[(a.unique_name, "u", [73])], []], "wrong destination"
        assert sum(m.reply_serial == error.reply_serial for m in messages[0]) == 1
    finally:
        if child.returncode is None:
            child.terminate()
        await child.wait()
        for client in (a, b):
            client.disconnect()
            await client.wait_for_disconnect()


@pytest.mark.parametrize("fault,reason", [
    ("clean", None), ("body", "nonempty error"), ("stale", "stale row"),
    ("destination", "wrong destination"),
])
def test_f03(fault, reason):
    async def run():
        await asyncio.wait_for(check(fault), 10)
    if reason is None:
        asyncio.run(run())
    else:
        with pytest.raises(AssertionError, match=reason):
            asyncio.run(run())

