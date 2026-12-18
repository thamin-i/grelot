"""M07. Independent clients for Control1 and X11 interaction."""
import asyncio
from contextlib import contextmanager, suppress
import json
import os
from pathlib import Path
import re
import subprocess as sp
import xml.etree.ElementTree as ET

from dbus_next import MessageType, NameFlag, Variant
from dbus_next.service import ServiceInterface, method
import pytest

from conftest import stop, tool, wait_for
from test_delivery import BIN, CONTROL, CONTROL_PATH, ERR, STANDARD, X11, bus_call, clients, daemon
from test_delivery import environment, exchange, mapped_windows, owner, private_bus, until
from test_presentation import click, listen, rectangle, send, wait_signals


async def control(client, method, signature="", *args):
    return await exchange(client, method, signature, list(args),
                          destination=CONTROL, path=CONTROL_PATH, interface=CONTROL)


async def ctl(*args, env=None, value=None, timeout=7):
    proc=await asyncio.create_subprocess_exec(BIN/"grelotctl",*args,env=env,
        stdin=sp.PIPE,stdout=sp.PIPE,stderr=sp.PIPE)
    out,err=await asyncio.wait_for(proc.communicate(value),timeout)
    return proc.returncode,out,err


def result(reply):
    assert reply.message_type==MessageType.METHOD_RETURN, reply.error_name
    return reply.body


def denied(reply,error):
    assert reply.message_type==MessageType.ERROR
    assert reply.error_name==error


def target(id=None, output=None):
    fields={}
    if id is not None:
        fields["id"]=Variant("u",id)
    if output is not None:
        fields["output"]=Variant("s",output)
    return fields


def named(title):
    proc=sp.run(["xdotool","search","--onlyvisible","--name",f"^{re.escape(title)}$"],
                capture_output=True,text=True,timeout=3)
    return [int(value) for value in proc.stdout.split()]


def click_dismiss_all(panel):
    # X11 can map Pending before GTK's first frame. Wait for text in the
    # interior of the button, without depending on its theme or text color.
    with X11() as display:
        wait_for(lambda: len(set(display.pixels(panel, 24, 16, 62, 16))) > 1)
    click(panel, 54, 24)


def focused():
    value=sp.run(["xdotool","getwindowfocus"],capture_output=True,text=True,timeout=3)
    return int(value.stdout) if value.returncode==0 and value.stdout.strip().isdigit() else 0


def key(*keys):
    tool("xdotool","key",*keys)


def app_focus(window):
    tool("xdotool","windowactivate","--sync",str(window))
    assert focused()==window


def let_status(client, predicate):
    async def current():
        revision, raw=result(await control(client,"GetStatus"))
        snapshot={k:v.value for k,v in raw.items()}
        return (revision,snapshot) if predicate(snapshot) else None
    return until(current)


def test_m07_control_discovery_and_status(tmp_path):
    async def run():
        env=environment(tmp_path)
        with private_bus(tmp_path,env,activation=True) as (_,address):
            env=env|{"DBUS_SESSION_BUS_ADDRESS":address}
            async with clients(address,count=2) as (first,second):
                failure=await ctl("status","--json",env=env)
                assert failure[:2]==(3,b"") and json.loads(failure[2])["error"]["category"]=="unavailable"
                assert await owner(first) is None
                await second.request_name(CONTROL,NameFlag.DO_NOT_QUEUE)
                await first.request_name(STANDARD,NameFlag.DO_NOT_QUEUE)
                assert (await ctl("pending",env=env))[0]==3
                await second.release_name(CONTROL)
                await first.release_name(STANDARD)
                last=0
                for trial in range(2):
                    async with daemon(env,first) as (_,unique):
                        assert await owner(first,CONTROL)==await owner(first)==unique
                        xml=await exchange(first,"Introspect",destination=CONTROL,
                            path=CONTROL_PATH,interface="org.freedesktop.DBus.Introspectable")
                        node=ET.fromstring(result(xml)[0])
                        own=next(i for i in node.findall("interface") if i.attrib["name"]==CONTROL)
                        assert len(own.findall("method"))==16
                        assert [i.attrib["name"] for i in own.findall("signal")]==["StatusChanged"]
                        signals=[]
                        match=f"type='signal',interface='{CONTROL}',member='StatusChanged'"
                        await bus_call(first,"AddMatch","s",[match])
                        def receive(message):
                            if message.interface==CONTROL and message.member=="StatusChanged":
                                signals.append((message.sender,message.signature,message.body))
                        first.add_message_handler(receive)
                        try:
                            initial, _=result(await control(first,"GetStatus"))
                            assert initial==0
                            id=await send(second,"PRIVATE_STATUS_SENTINEL","PRIVATE payload")
                            rev, snapshot=await let_status(first,lambda s:s["visible_count"]==1)
                            assert set(snapshot)=={"locked","pending_open","pending_count","visible_count",
                                                  "waiting_count","retained_count","restart_pending"}
                            assert snapshot["pending_count"]==1
                            assert rev>initial
                            async def advertised():
                                return (unique,"t",[rev]) in signals
                            await until(advertised)
                            cli=await ctl("status","--json",env=env)
                            assert cli[0]==0 and not cli[2] and b"PRIVATE" not in cli[1]
                            assert json.loads(cli[1])["result"]=={"revision":rev,"snapshot":snapshot}
                            denied(await control(first,"Dismiss","a{sv}", {"id":Variant("s",str(id))}),ERR+"InvalidArgs")
                            denied(await control(first,"Next","a{sv}",target(id)),ERR+"InvalidArgs")
                            denied(await control(first,"DismissAll","a{sv}",{"any":Variant("b",True)}),ERR+"InvalidArgs")
                            denied(await control(first,"Dismiss","a{sv}",target(id=0)),ERR+"InvalidArgs")
                            denied(await control(first,"Focus","a{sv}",target(id,output="absent")),
                                   CONTROL+".Error.UnknownOutput")
                            denied(await exchange(first,"CloseNotification","u",[id]),ERR+"AccessDenied")
                            denied(await control(first,"PurgePending","b",False),CONTROL+".Error.ConfirmationRequired")
                            hold, = result(await control(first, "Lock"))
                            assert result(await control(first, "CheckHold", "s", hold)) == ["active"]
                            assert result(await control(first, "Unlock", "s", hold)) == []
                            await let_status(first, lambda s: s["visible_count"] == 1)
                            assert (await ctl("dismiss","--id","0",env=env))[0]==2
                            assert result(await control(first,"Dismiss","a{sv}",target(id)))==[]
                            assert result(await control(first,"DismissAll","a{sv}",{}))==[0]
                            last=rev
                        finally:
                            first.remove_message_handler(receive)
                            await bus_call(first,"RemoveMatch","s",[match])
                assert last>0 and await owner(first) is None
    asyncio.run(run())
    print("M07 Control1 16 methods, shared unique owner, nonactivation, owner restart, revision-only status")


def test_m07_live_keyboard_and_stale_gesture(tmp_path):
    async def run():
        env=environment(tmp_path,"animation.enabled=false\n")
        with X11() as x11:
            app=x11.keyboard()
            app_focus(app)
            async with clients(count=2) as (first,second), daemon(env,first) as (_,unique):
                seen,unrelated=listen(first,unique),listen(second,unique)
                id=await send(first,"Keyboard","Lots of wrapped text. "*60,actions=("default","Read","x","Extra"),
                              hints={"resident":Variant("b",True)})
                toast,=wait_for(mapped_windows)
                assert focused()==app
                key("a")
                assert wait_for(lambda:x11.typed(app)), "passive delivery consumed a key"
                assert (await ctl("focus","--id",str(id),env=env))==(0,b"",b"")
                panel,=wait_for(lambda:named("Grelot keyboard"))
                assert focused()==panel
                assert "_NET_WM_WINDOW_TYPE_DIALOG" in tool("xprop","-id",hex(panel),"_NET_WM_WINDOW_TYPE")
                x,y,w,h=rectangle(toast)
                def separate():
                    xx,yy,ww,hh=rectangle(panel)
                    return xx>=x+w or x>=xx+ww or yy>=y+h or y>=yy+hh
                wait_for(separate)
                original_h=h
                assert result(await control(second,"ToggleExpand","a{sv}",target(id)))==[]
                wait_for(lambda:rectangle(toast)[3]>original_h)
                assert (await ctl("expand","--id",str(id),env=env))[0]==0
                wait_for(lambda:rectangle(toast)[3]==original_h)
                assert result(await control(second,"ShowActions","a{sv}",target(id)))==[]
                await asyncio.sleep(.07)
                key("Return")
                try:
                    await wait_signals(seen,2)
                except AssertionError:
                    print("keyboard action events", seen, "focused", focused(), "panel", panel)
                    raise
                assert seen[-1][0]=="ActionInvoked" and seen[-1][2]==[id,"default"]
                assert panel in named("Grelot keyboard") and not unrelated
                key("Tab","ISO_Left_Tab")
                tool("xdotool","keydown","Return")
                await asyncio.sleep(.035)
                assert await send(first,"Replaced","Changed",replaces=id,actions=("other","Other"),
                                  hints={"resident":Variant("b",True)})==id
                await asyncio.sleep(.1)
                tool("xdotool","keyup","Return")
                await asyncio.sleep(.08)
                assert len(seen)==2 and not unrelated
                key("Escape")
                wait_for(lambda:not named("Grelot keyboard"))
                wait_for(lambda:focused()==app)
                assert result(await control(second,"Focus","a{sv}",target(id)))==[]
                alternate=x11.keyboard()
                app_focus(alternate)
                wait_for(lambda:not named("Grelot keyboard"))
                assert focused()==alternate
                assert (await ctl("dismiss","--id",str(id),env=env))==(0,b"",b"")
                await wait_signals(seen,3)
                assert seen[-1][2]==[id,2]
    asyncio.run(run())
    print("M07 GTK dialog, passive typing, expansion, one activation, stale Enter rejection and intentional focus switch")


@pytest.mark.parametrize("policy,choice",[
    ("newest-focused","right-new"),("oldest-focused","right-old"),
    ("newest-global","left"),("oldest-global","right-old"),("highest-urgency","left"),
])
def test_m07_targeting_two_outputs(tmp_path,policy,choice):
    async def run():
        tool("xrandr","--setmonitor","LEFT","640/170x720/190+0+0","none")
        tool("xrandr","--setmonitor","RIGHT","640/170x720/190+640+0","screen")
        try:
            with X11() as x:
                app=x.keyboard(mapped=False)
                tool("xprop","-id",hex(app),"-f","_NET_WM_WINDOW_TYPE","32a",
                     "-set","_NET_WM_WINDOW_TYPE","_NET_WM_WINDOW_TYPE_DIALOG")
                x.x.XMapWindow(x.display,app)
                x.x.XSync(x.display,0)
                app_focus(app)
                tool("xdotool","windowmove",str(app),"880","100")
                wait_for(lambda:rectangle(app)[0]>=640)
                env=environment(tmp_path,f'layout.output="RIGHT"\nanimation.enabled=false\nkeyboard.default_target="{policy}"\n')
                async with clients() as (client,), daemon(env,client) as (_,unique):
                    seen=listen(client,unique)
                    ids={}
                    for label,point in [("right-old",880),("right-new",880),("left-early",100),("left",100)]:
                        ids[label]=await send(client,label,hints={"x":Variant("i",point),"y":Variant("i",65),
                            "urgency":Variant("y",2 if label.startswith("left") else 1)})
                    await let_status(client,lambda s:s["visible_count"]==4)
                    assert result(await control(client,"Dismiss","a{sv}",{}))==[]
                    await wait_signals(seen,1)
                    assert seen[0][2]==[ids[choice],2]
                    denied(await control(client,"Dismiss","a{sv}",target(ids["left-early"],"RIGHT")),CONTROL+".Error.NoTarget")
                    assert not named("Grelot keyboard")
        finally:
            for name in ("LEFT","RIGHT"):
                sp.run(["xrandr","--delmonitor",name],capture_output=True,timeout=3)
    asyncio.run(run())
    print(f"M07 targeting {policy} -> {choice} on two outputs")


def test_m07_pending_capacity_and_bulk_snapshot(tmp_path):
    async def run():
        env=environment(tmp_path,"animation.enabled=false\nbehavior.max_visible=2\n"
            "behavior.default_timeout_ms=160\nlimits.max_notifications=5\nlimits.reserved_critical_notifications=0\n")
        async with clients(count=2) as (first,other),daemon(env,first) as (_,unique):
            seen,excluded=listen(first,unique),listen(other,unique)
            pinned=await send(first,"Retained","Full text living after the toast",timeout=-1,actions=("go","Retained action"))
            await let_status(first,lambda s:s["retained_count"]==1)
            live=[await send(first,f"Visible {i}") for i in range(2)]
            waiting=[await send(first,f"Waiting {i}") for i in range(2)]
            await let_status(first,lambda s:s["visible_count"]==2 and s["waiting_count"]==2)
            result_=await exchange(other,"Notify","susssasa{sv}i",["",0,"","Rejected","",[],{},0])
            denied(result_,ERR+"LimitsExceeded")
            warning,=wait_for(lambda:named("Grelot capacity"))
            click(warning,100,48)
            pending,=wait_for(lambda:named("Grelot Pending"))
            await let_status(first,lambda s:s["pending_open"] and s["pending_count"]==5)
            assert not seen and not excluded
            assert (await ctl("dismiss","--all","--json",env=env))==(0,b'{"ok":true,"result":{"dismissed":2}}\n',b"")
            await wait_signals(seen,2)
            assert {tuple(event[2]) for event in seen}=={(i,2) for i in live}
            await let_status(first,lambda s:s["pending_count"]==3 and s["visible_count"]==2)
            app_focus(pending)
            key("Escape")
            wait_for(lambda:not named("Grelot Pending"))
            await let_status(first,lambda s:not s["pending_open"] and s["pending_count"]==3)
            assert (await ctl("pending",env=env))[0]==0
            pending,=wait_for(lambda:named("Grelot Pending"))
            click_dismiss_all(pending)
            await wait_signals(seen,5)
            assert {tuple(event[2]) for event in seen[2:]}=={(i,2) for i in (pinned,*waiting)}
            assert not excluded
            await let_status(first,lambda s:s["pending_count"]==0 and s["visible_count"]==0)
            assert result(await control(other,"DismissAll","a{sv}",{}))==[0]
    asyncio.run(run())
    print("M07 live Pending deduplication, capacity launcher, visible bulk snapshot, reopening and list-wide reason 2")


class Later(ServiceInterface):
    def __init__(self):
        super().__init__(CONTROL)
        self.unlocks=[]
        self.purges=0
    @method()
    def Lock(self) -> "s":
        return "fixture-hold"
    @method()
    def LockWithId(self, key: "s") -> "s":
        return key
    @method()
    def CheckHold(self, key: "s") -> "s":
        return "active" if key=="fixture-hold" else "absent"
    @method()
    def Unlock(self, key: "s"):
        self.unlocks.append(key)
        if key!="fixture-hold":
            from dbus_next import DBusError
            raise DBusError(ERR+"AccessDenied","PRIVATE response body")
    @method()
    def Reload(self) -> "asa{s(vv)}":
        return [["sound.volume"],{"behavior.icon_mode":[Variant("s","multi"),Variant("s","static")]}]
    @method()
    def PurgePending(self, confirmed: "b") -> "t":
        assert confirmed
        self.purges+=1
        return 2


def test_m07_later_methods_and_private_cli_framing(tmp_path):
    async def run():
        env=environment(tmp_path)
        async with clients(count=2) as (peer,client):
            later=Later()
            peer.export(CONTROL_PATH,later)
            await peer.request_name(CONTROL,NameFlag.DO_NOT_QUEUE)
            await peer.request_name(STANDARD,NameFlag.DO_NOT_QUEUE)
            assert result(await control(client,"LockWithId","s","fixture-hold"))==["fixture-hold"]
            assert result(await control(client,"CheckHold","s","fixture-hold"))==["active"]
            assert await ctl("lock",env=env)==(0,b"fixture-hold\n",b"")
            for data in (b"fixture-hold",b"fixture-hold\n"):
                rc,out,err=await ctl("unlock","--json",env=env,value=data)
                assert rc==0 and not err and json.loads(out)=={"ok":True,"result":None}
            for data in (b"",b"\n",b"fixture-hold\n\n",b"invalid\r",b"bad\0",b"\xff",b"x"*1025):
                rc,out,err=await ctl("unlock","--json",env=env,value=data)
                assert rc==2 and not out and b"fixture-hold" not in err
            rc,out,err=await ctl("unlock","fixture-hold",env=env)
            assert rc==2 and not out and b"fixture-hold" not in err
            import pty
            master,slave=pty.openpty()
            try:
                terminal=await asyncio.create_subprocess_exec(BIN/"grelotctl","unlock",env=env,
                    stdin=slave,stdout=sp.PIPE,stderr=sp.PIPE)
                out,err=await asyncio.wait_for(terminal.communicate(),3)
                assert terminal.returncode==2 and not out and b"fixture-hold" not in err
            finally:
                os.close(master)
                os.close(slave)
            writer=await asyncio.create_subprocess_exec(BIN/"grelotctl","unlock",env=env,
                    stdin=sp.PIPE,stdout=sp.PIPE,stderr=sp.PIPE)
            writer.stdin.write(b"fixture-hold")
            await writer.stdin.drain()
            assert await asyncio.wait_for(writer.wait(),4)==2
            writer.stdin.close()
            assert later.unlocks==["fixture-hold","fixture-hold"]
            rc,out,err=await ctl("unlock","--json",env=env,value=b"mismatch")
            assert rc==5 and not out and b"mismatch" not in err and b"PRIVATE" not in err
            rc,out,err=await ctl("pending","purge","--json",env=env)
            assert rc==7 and not out and not later.purges
            assert await ctl("pending","purge","--yes",env=env)==(0,b"2\n",b"")
            rc,out,err=await ctl("reload","--json",env=env)
            assert rc==0 and not err
            assert json.loads(out)["result"]=={"applied":["sound.volume"],"restart_pending":
                {"behavior.icon_mode":{"active":"multi","requested":"static"}}}
    asyncio.run(run())
    print("M07 controlled later methods, exact EOF framing, held writer timeout, explicit purge and reload streams")



def test_m07_custom_navigation_and_link_prompt(tmp_path, monkeypatch):
    from test_presentation import handler_environment, large_desktop
    async def run():
        with large_desktop(tmp_path) as desktop:
            monkeypatch.setenv("DISPLAY", desktop["DISPLAY"])
            extra='''animation.enabled=false
links.confirmation="always"
links.on_open="keep"
keyboard.next=["n"]
keyboard.previous=["p"]
keyboard.next_control=["f"]
keyboard.previous_control=["b"]
keyboard.activate=["a"]
keyboard.expand=["e"]
keyboard.dismiss=["d"]
keyboard.exit=["Escape"]
'''
            env,opened=handler_environment(tmp_path,extra)
            with X11() as x11:
                app=x11.keyboard()
                app_focus(app)
                async with clients(count=2) as (client,controls),daemon(env,client) as (_,unique):
                    seen=listen(client,unique)
                    a=await send(client,"First",'<a href="https://example.test/fixture">Link</a>',
                        actions=("default","Read first"),hints={"resident":Variant("b",True)})
                    b=await send(client,"Second","Second text",
                        actions=("default","Read second"),hints={"resident":Variant("b",True)})
                    await let_status(controls,lambda s:s["visible_count"]==2)
                    assert focused()==app
                    assert await ctl("focus","--id",str(a),env=env)==(0,b"",b"")
                    panel,=wait_for(lambda:named("Grelot keyboard"))
                    assert focused()==panel
                    assert await ctl("next",env=env)==(0,b"",b"")
                    assert await ctl("invoke",env=env)==(0,b"",b"")
                    await wait_signals(seen,1)
                    assert seen[-1][2]==[b,"default"]
                    assert result(await control(controls,"Previous","a{sv}",{}))==[]
                    assert result(await control(controls,"InvokeDefault","a{sv}",{}))==[]
                    await wait_signals(seen,2)
                    assert seen[-1][2]==[a,"default"]
                    key("n")
                    await asyncio.sleep(.2)
                    key("a")
                    await wait_signals(seen,4)
                    assert seen[-1][2]==[b,"default"]
                    key("p")
                    await asyncio.sleep(.2)
                    toast=min(mapped_windows(),key=lambda w:rectangle(w)[1])
                    before=rectangle(toast)[3]
                    key("b")
                    await asyncio.sleep(.12)
                    key("a")  # Reverse Tab from Body to Link enters the prompt.
                    wait_for(lambda:rectangle(toast)[3]>before)
                    assert not opened.exists()
                    def buttons():
                        height = rectangle(toast)[3]
                        return x11.pixels(toast, 20, height - 46, 360, 28)
                    highlighted = wait_for(buttons)
                    key("f")
                    wait_for(lambda: (current := buttons()) and current != highlighted)
                    key("a") # Copy, without invoking the handler.
                    assert x11.clipboard()=="https://example.test/fixture"
                    highlighted = wait_for(buttons)
                    key("f")
                    wait_for(lambda: (current := buttons()) and current != highlighted)
                    key("a") # Cancel.
                    await asyncio.sleep(.08)
                    assert not opened.exists() and len(seen)==4
                    assert result(await control(controls,"Next","a{sv}",{}))==[]
                    assert await ctl("previous",env=env)==(0,b"",b"")
                    toast=min(mapped_windows(),key=lambda w:rectangle(w)[1])
                    before=rectangle(toast)[3]
                    key("b")
                    await asyncio.sleep(.13)
                    key("a") # Open the selected link's confirmation.
                    wait_for(lambda:rectangle(toast)[3]>before)
                    key("a")
                    wait_for(opened.exists)
                    assert json.loads(opened.read_text().splitlines()[0])=="https://example.test/fixture"
                    wait_for(lambda:not named("Grelot keyboard"))
                    assert all(record[2][0] in (a,b) for record in seen)
    asyncio.run(run())
    print("M07 custom keys under focus_follows_mouse=no, CLI/direct navigation, reverse links, copy/cancel/open")


def test_m07_notify_send_tags_and_graphical_transfer(tmp_path):
    async def run():
        env=environment(tmp_path,"animation.enabled=false\n")
        source=tmp_path/"source"
        copied=tmp_path/"copied"
        source.write_bytes(bytes(range(256))*2048)
        client_script=tmp_path/"transfer.py"
        client_script.write_text('''
import os, sys, threading
import gi
gi.require_version("Gtk","4.0")
from gi.repository import Gio, GLib, Gtk
from pathlib import Path

source, dest = map(Path, sys.argv[1:])
standard="org.freedesktop.Notifications"
bus=Gio.bus_get_sync(Gio.BusType.SESSION)
win=Gtk.Window(title="Preparing transfer",default_width=240,default_height=110)
button=Gtk.Button(label="Copy fixture")
win.set_child(button)

def notify(replaces,progress):
    data=GLib.Variant("(susssasa{sv}i)",("Transfer fixture",replaces,"","Copying fixture",
         "Synthetic local file",[],{"value":GLib.Variant("i",progress)},0))
    reply=bus.call_sync(standard,"/org/freedesktop/Notifications",standard,
        "Notify",data,None,Gio.DBusCallFlags.NONE,3000,None)
    return reply.unpack()[0]

def copy():
    first=notify(0,0)
    with source.open("rb") as left,dest.open("wb") as right:
        for index in range(8):
            right.write(left.read(65536))
            assert notify(first,(index+1)*100//8)==first
    print(first, Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version(), flush=True)

button.connect("clicked", lambda b: threading.Thread(target=copy,daemon=True).start())
# Mapping can precede the first painted button. Publish the target only
# when the fixture can accept a real pointer click.
def ready(clock):
    if button.get_mapped() and button.get_width()>0 and button.get_height()>0:
        clock.disconnect(handler)
        win.set_title(f"Transfer fixture {os.getpid()}")

win.present()
handler=win.get_frame_clock().connect_after("after-paint",ready)
GLib.MainLoop().run()
''')
        async with clients(count=2) as (first,second),daemon(env,first) as (_,unique):
            seen,excluded=listen(first,unique),listen(second,unique)
            fixture_env={key:value for key,value in env.items() if key not in {"G_DBUS_DEBUG","G_MESSAGES_DEBUG"}}
            process=await asyncio.create_subprocess_exec("/usr/bin/python3",client_script,source,copied,
                env=fixture_env,stdout=sp.PIPE,stderr=sp.PIPE)
            try:
                window,=wait_for(lambda:named(f"Transfer fixture {process.pid}"))
                assert int(tool("xdotool","getwindowpid",str(window)))==process.pid
                # Start the timed notifications after GTK startup. The CLI
                # requests the server default lifetime for its replacement.
                version=tool("notify-send","--version")
                output=tool("notify-send","--print-id","--expire-time=0","--app-name=grelotctl",
                    "--hint","string:x-dunst-stack-tag:fixture","--hint","int:value:24","Notification client")
                first_id=int(output)
                await let_status(first,lambda s:s["pending_count"]==1)
                rc,out,err=await ctl("send","Native sender","--tag","fixture","--progress","70",env=env)
                assert rc==0 and not err
                tagged=int(out)
                assert first_id!=tagged
                await let_status(first,lambda s:s["pending_count"]==1)
                rc,out,err=await ctl("send","Replacement","--replaces-id",str(tagged),
                    "--tag","different","--progress","100",env=env)
                assert rc==0 and int(out)==tagged and not err
                assert (await ctl("send","Invalid","--progress","101",env=env))[0]==2
                await let_status(first,lambda s:s["pending_count"]==1)
                x,y,w,h=rectangle(window)
                click(window,w//2,h//2)
                reply=await asyncio.wait_for(process.stdout.readline(),6)
                id,*gtk_version=map(int,reply.split())
                assert copied.read_bytes()==source.read_bytes()
                denied(await exchange(second,"CloseNotification","u",[id]),ERR+"AccessDenied")
                await let_status(first,lambda s:s["pending_count"]==2)
            finally:
                process.terminate()
                await asyncio.wait_for(process.wait(),4)
            assert result(await exchange(first,"CloseNotification","u",[id]))==[]
            live=await send(first,"Owned",actions=("default","Read"))
            await let_status(second,lambda s:s["visible_count"]==2)
            assert result(await control(second,"InvokeDefault","a{sv}",target(live)))==[]
            await wait_signals(seen,2)
            assert seen[-2][0]=="ActionInvoked" and seen[-1][2]==[live,2] and not excluded
            print(f"M07 {version}, GTK transfer fixture {'.'.join(map(str,gtk_version))}, 8 progress replacements, explicit close and directed action")
    asyncio.run(run())


def test_m07_failed_uid_query_denies_state_and_mutation(tmp_path):
    async def run():
        env=environment(tmp_path)
        policy='<deny send_destination="org.freedesktop.DBus" send_interface="org.freedesktop.DBus" send_member="GetConnectionUnixUser"/>'
        with private_bus(tmp_path,env,policy=policy) as (_,address):
            env=env|{"DBUS_SESSION_BUS_ADDRESS":address}
            async with clients(address,count=2) as (first,second),daemon(env,first) as (_,unique):
                seen=listen(first,unique)
                id=await send(first,"Credential Fixture")
                wait_for(mapped_windows)
                for method, signature, args in (
                    ("GetStatus","",()),("Dismiss","a{sv}",(target(id),)),
                    ("Focus","a{sv}",(target(id),)),("OpenPending","",()),
                    ("PurgePending","b",(True,)),
                    ("Lock","",()),("CheckHold","s",("uid-fixture",)),("Unlock","s",("uid-fixture",)),
                ):
                    denied(await control(second,method,signature,*args),ERR+"AccessDenied")
                assert not seen and not named("Grelot keyboard") and not named("Grelot Pending")
                denied(await exchange(second,"CloseNotification","u",[id]),ERR+"AccessDenied")
                assert result(await exchange(first,"CloseNotification","u",[id]))==[]
                await wait_signals(seen,1)
                assert seen[0][2]==[id,3]
    asyncio.run(run())
    print("M07 actual session-bus credential lookup denied; status and mutations rejected; standard owner still closes")


def test_m07_focus_entry_cancels_when_target_closes(tmp_path):
    async def run():
        env=environment(tmp_path,"animation.enabled=false\n")
        with X11() as x11:
            app=x11.keyboard()
            app_focus(app)
            async with clients(count=2) as (first,other),daemon(env,first) as (_,unique):
                seen=listen(first,unique)
                id=await send(first,"Focus race")
                await let_status(other,lambda s:s["visible_count"]==1)
                x11.grab()
                try:
                    pending=asyncio.create_task(control(other,"Focus","a{sv}",target(id)))
                    await asyncio.sleep(.15)
                    assert not pending.done()
                    assert result(await exchange(first,"CloseNotification","u",[id]))==[]
                    reply=await pending
                    assert reply.error_name in (CONTROL+".Error.NoTarget",CONTROL+".Error.ActionUnavailable")
                finally:
                    x11.ungrab()
                await wait_signals(seen,1)
                assert not named("Grelot keyboard") and focused()==app
                await let_status(other,lambda s:s["visible_count"]==0)
    asyncio.run(run())
    print("M07 close during provisional focus, stale panel rejected, prior app focused")


def test_m07_simulated_lock_during_panel_entry():
    case="runtime::service::tests::simulated_lock_closes_pending_and_cancels_keyboard_entry"
    log=sp.run(["cargo","test","--locked","-p","grelot","--lib","--","--ignored","--exact",case,"--nocapture"],
               capture_output=True,text=True,timeout=22)
    assert log.returncode==0, log.stdout+log.stderr
    assert "cancelled focus entry and closed Pending; only toast returned" in log.stdout
    print(log.stdout.strip())


def test_m07_keyboard_chord_accepts_modifier_first_release(tmp_path):
    async def run():
        env = environment(tmp_path, "animation.enabled=false\n")
        with X11() as display:
            app = display.keyboard()
            app_focus(app)
            async with clients() as (bus,), daemon(env, bus) as (_, unique):
                seen = listen(bus, unique)
                ident = await send(bus, "Keyboard chord", "Fixture body",
                                   actions=("default", "Open", "first", "First", "last", "Last"),
                                   hints={"resident": Variant("b", True)})
                await let_status(bus, lambda s: s["visible_count"] == 1)
                assert result(await control(bus, "ShowActions", "a{sv}", target(ident))) == []
                panel, = wait_for(lambda: named("Grelot keyboard"))
                wait_for(lambda: focused() == panel)
                await asyncio.sleep(.075)
                try:
                    for _ in range(2):
                        tool("xdotool", "keydown", "Shift_L", "keydown", "Tab", "keyup", "Shift_L", "keyup", "Tab")
                        await asyncio.sleep(.075)
                finally:
                    tool("xdotool", "keyup", "Shift_L", "Tab")
                key("Return")
                await wait_signals(seen, 2)
                assert seen[-1] == ("ActionInvoked", bus.unique_name, [ident, "last"])
                assert named("Grelot keyboard") == [panel] and mapped_windows()
                key("Escape")
                wait_for(lambda: not named("Grelot keyboard") and focused() == app)
    asyncio.run(run())
