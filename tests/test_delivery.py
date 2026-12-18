"""M04 independent clients for the real daemon and desktop."""
import asyncio
from contextlib import asynccontextmanager, contextmanager, suppress
import ctypes
import os
from pathlib import Path
import re
import signal
import subprocess as sp
import time
import tomllib
from xml.sax.saxutils import escape

from dbus_next import Message, MessageFlag, MessageType
from dbus_next.aio import MessageBus
from conftest import wait_for, stop, tool

BIN = Path(os.environ["CARGO_TARGET_DIR"]) / "debug"
STANDARD = "org.freedesktop.Notifications"
PATH = "/org/freedesktop/Notifications"
CONTROL = "io.github.grelot_development.Grelot.Control1"
CONTROL_PATH = "/io/github/grelot_development/Grelot/Control1"
BUS = "org.freedesktop.DBus"
BUS_PATH = "/org/freedesktop/DBus"
ERR = "org.freedesktop.DBus.Error."


async def exchange(client, member, signature="", body=None, *,
                   destination=STANDARD, path=PATH, interface=STANDARD, flags=MessageFlag.NONE):
    message = Message(destination=destination, path=path, interface=interface, member=member,
                      signature=signature, body=body or [], flags=flags)
    reply = await asyncio.wait_for(client.call(message), 3)
    assert reply.reply_serial == message.serial and reply.destination == client.unique_name
    return reply


async def bus_call(client, member, signature="", body=None):
    return await exchange(client, member, signature, body, destination=BUS, path=BUS_PATH,
                          interface=BUS)


async def owner(client, name=STANDARD):
    reply = await bus_call(client, "GetNameOwner", "s", [name])
    if reply.message_type == MessageType.ERROR:
        assert reply.error_name == ERR + "NameHasNoOwner"
        return None
    (unique,) = reply.body
    assert unique.startswith(":")
    return unique


async def until(function, seconds=4):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if result := await function():
            return result
        await asyncio.sleep(.015)
    raise AssertionError("timed out waiting for bus or presentation")


def note(summary="Example", timeout=0, replaces=0, hints=None, body=""):
    return ["", replaces, "", summary, body, [], hints or {}, timeout]


async def notify(client, summary="Example", timeout=0, replaces=0, hints=None, body=""):
    return await exchange(client, "Notify", "susssasa{sv}i", note(summary, timeout, replaces, hints, body))


def new_id(reply):
    assert reply.message_type == MessageType.METHOD_RETURN, reply.error_name
    assert reply.signature == "u" and len(reply.body) == 1 and reply.body[0]>0
    return reply.body[0]


def windows(env=None):
    command=["xwininfo","-root","-tree"]
    # xwininfo walks the tree using several round trips. An expired toast
    # can disappear after enumeration, so repeat just that raced observation.
    for _ in range(4):
        observed=sp.run(command,env=env,capture_output=True,text=True,timeout=3)
        if observed.returncode==0:
            return [int(line,16) for line in re.findall(r'(0x[0-9a-f]+) "Grelot":',observed.stdout)]
        if "Bad Window" not in observed.stderr and "Bad Drawable" not in observed.stderr:
            break
    observed.check_returncode()


def liveness(window, env=None):
    info=sp.run(["xwininfo","-id",hex(window)],env=env,capture_output=True,text=True,timeout=3)
    return "IsViewable" in info.stdout


def mapped_windows(env=None):
    return [window for window in windows(env) if liveness(window,env)]


def changed_pixels(connection,window,previous):
    current=connection.pixels(window)
    return bool(current) and current!=previous


def capture(client, service, signals):
    def collect(message):
        if message.sender==service and message.message_type==MessageType.SIGNAL and message.member=="NotificationClosed":
            signals.append((message.destination,message.signature,message.body))
    client.add_message_handler(collect)


def environment(tmp, config=""):
    location=tmp / "config"
    (location/"grelot").mkdir(parents=True,exist_ok=True)
    (location/"grelot/config.toml").write_text(config)
    return os.environ | {"XDG_CONFIG_HOME":str(location),"G_DBUS_DEBUG":"all","G_MESSAGES_DEBUG":"all"}


@asynccontextmanager
async def clients(address=None, count=1):
    connections=[await MessageBus(bus_address=address).connect() for _ in range(count)]
    try:
        yield connections
    finally:
        for connection in connections:
            connection.disconnect()
        for connection in connections:
            with suppress(EOFError,ConnectionError):
                await connection.wait_for_disconnect()


@asynccontextmanager
async def daemon(env, client):
    proc=await asyncio.create_subprocess_exec(BIN/"grelot",env=env,stdout=sp.PIPE,stderr=sp.PIPE)
    try:
        unique=await until(lambda: owner(client))
        assert await owner(client,CONTROL)==unique
        yield proc,unique
    finally:
        if proc.returncode is None:
            proc.terminate()
        out,err=await asyncio.wait_for(proc.communicate(),5)
        assert not out and b"PRIVATE" not in err


@contextmanager
def private_bus(tmp, env, activation=False, policy="", *, service_directory=None):
    svc = service_directory or tmp / "services"
    svc.mkdir(parents=True, exist_ok=True)
    tmp.mkdir(parents=True, exist_ok=True)
    if activation:
        config=Path("support/dbus/org.freedesktop.Notifications.service.in").read_text()
        (svc/f"{STANDARD}.service").write_text(config.replace("@GRELOT_EXEC@",str(BIN/"grelot")))
    cfg=tmp/"bus.conf"
    cfg.write_text(f"""<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen>
    <auth>EXTERNAL</auth><servicedir>{escape(str(svc))}</servicedir>
    <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/>
    <allow own="*"/>{policy}</policy></busconfig>""")
    p=sp.Popen(["dbus-daemon","--nofork","--print-address=1",f"--config-file={cfg}"],
                stdout=sp.PIPE,stderr=sp.PIPE,env=env,text=True)
    try:
        address=p.stdout.readline().strip()
        assert address.startswith("unix:")
        yield p,address
    finally:
        stop(p)
        p.stdout.close()
        p.stderr.close()


class X11:
    """Small Xlib client for server grabs, keyboard input and pixel observation."""
    def __init__(self, display=None):
        self.x=ctypes.CDLL("libX11.so.6")
        types={
            "XOpenDisplay":(ctypes.c_void_p,[ctypes.c_char_p]),
            "XInternAtom":(ctypes.c_ulong,[ctypes.c_void_p,ctypes.c_char_p,ctypes.c_int]),
            "XGetSelectionOwner":(ctypes.c_ulong,[ctypes.c_void_p,ctypes.c_ulong]),
            "XConvertSelection":(ctypes.c_int,[ctypes.c_void_p,ctypes.c_ulong,ctypes.c_ulong,ctypes.c_ulong,ctypes.c_ulong,ctypes.c_ulong]),
            "XGetWindowProperty":(ctypes.c_int,[ctypes.c_void_p,ctypes.c_ulong,ctypes.c_ulong,ctypes.c_long,ctypes.c_long,
                                            ctypes.c_int,ctypes.c_ulong,ctypes.POINTER(ctypes.c_ulong),ctypes.POINTER(ctypes.c_int),
                                            ctypes.POINTER(ctypes.c_ulong),ctypes.POINTER(ctypes.c_ulong),ctypes.POINTER(ctypes.c_void_p)]),
            "XFree":(ctypes.c_int,[ctypes.c_void_p]),
            "XCloseDisplay":(ctypes.c_int,[ctypes.c_void_p]),
            "XDefaultRootWindow":(ctypes.c_ulong,[ctypes.c_void_p]),
            "XGrabServer":(ctypes.c_int,[ctypes.c_void_p]),
            "XUngrabServer":(ctypes.c_int,[ctypes.c_void_p]),
            "XSync":(ctypes.c_int,[ctypes.c_void_p,ctypes.c_int]),
            "XCreateSimpleWindow":(ctypes.c_ulong,[ctypes.c_void_p,ctypes.c_ulong,ctypes.c_int,ctypes.c_int,
                                     ctypes.c_uint,ctypes.c_uint,ctypes.c_uint,ctypes.c_ulong,ctypes.c_ulong]),
            "XMapWindow":(ctypes.c_int,[ctypes.c_void_p,ctypes.c_ulong]),
            "XSelectInput":(ctypes.c_int,[ctypes.c_void_p,ctypes.c_ulong,ctypes.c_long]),
            "XCheckWindowEvent":(ctypes.c_int,[ctypes.c_void_p,ctypes.c_ulong,ctypes.c_long,ctypes.c_void_p]),
            "XGetImage":(ctypes.c_void_p,[ctypes.c_void_p,ctypes.c_ulong,ctypes.c_int,ctypes.c_int,ctypes.c_uint,
                                        ctypes.c_uint,ctypes.c_ulong,ctypes.c_int]),
            "XGetPixel":(ctypes.c_ulong,[ctypes.c_void_p,ctypes.c_int,ctypes.c_int]),
            "XSetErrorHandler":(ctypes.c_void_p,[ctypes.c_void_p]),
            "XDestroyImage":(ctypes.c_int,[ctypes.c_void_p]),
        }
        for name,(result,args) in types.items():
            f=getattr(self.x,name)
            f.restype=result
            f.argtypes=args
        self.display=self.x.XOpenDisplay(display.encode() if display else None)
        assert self.display
        # A window can disappear between XGetWindowAttributes and XGetImage.
        error_handler=ctypes.CFUNCTYPE(ctypes.c_int,ctypes.c_void_p,ctypes.c_void_p)
        self.ignore_error=error_handler(lambda _display,_error: 0)
        self.prior_error=self.x.XSetErrorHandler(ctypes.cast(self.ignore_error,ctypes.c_void_p))

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.x.XCloseDisplay(self.display)
        self.x.XSetErrorHandler(self.prior_error)

    def selection(self,name):
        return self.x.XGetSelectionOwner(self.display,self.x.XInternAtom(self.display,name.encode(),0))

    def clipboard(self):
        atom=lambda name:self.x.XInternAtom(self.display,name,0)
        root=self.x.XDefaultRootWindow(self.display)
        request=self.x.XCreateSimpleWindow(self.display,root,0,0,1,1,0,0,0)
        selected,target,property_=(atom(name) for name in (b"CLIPBOARD",b"UTF8_STRING",b"GRELOT_FIXTURE_CLIPBOARD"))
        wait_for(lambda: self.x.XGetSelectionOwner(self.display, selected))
        self.x.XConvertSelection(self.display,selected,target,property_,request,0)
        self.x.XSync(self.display,0)

        def data():
            actual=ctypes.c_ulong()
            fmt=ctypes.c_int()
            size=ctypes.c_ulong()
            left=ctypes.c_ulong()
            value=ctypes.c_void_p()
            status=self.x.XGetWindowProperty(self.display,request,property_,0,4096,0,target,
                ctypes.byref(actual),ctypes.byref(fmt),ctypes.byref(size),ctypes.byref(left),ctypes.byref(value))
            try:
                return ctypes.string_at(value,size.value).decode() if status==0 and fmt.value==8 and not left.value else None
            finally:
                if value.value:self.x.XFree(value)
        return wait_for(data)

    def grab(self):
        self.x.XGrabServer(self.display)
        self.x.XSync(self.display,0)

    def ungrab(self):
        self.x.XUngrabServer(self.display)
        self.x.XSync(self.display,0)

    def keyboard(self, mapped=True):
        root=self.x.XDefaultRootWindow(self.display)
        window=self.x.XCreateSimpleWindow(self.display,root,100,100,320,160,0,0,0x444444)
        self.x.XSelectInput(self.display,window,1)
        if mapped:
            self.x.XMapWindow(self.display,window)
        self.x.XSync(self.display,0)
        return window

    def typed(self,window):
        buf=ctypes.create_string_buffer(256)
        return self.x.XCheckWindowEvent(self.display,window,1,buf)

    def pixels(self,window,x=14,y=6,width=340,height=65):
        image=self.x.XGetImage(self.display,window,x,y,width,height,0xffffff,2)
        if not image:
            return ()
        try:
            return tuple(self.x.XGetPixel(image,x,y) for y in range(height) for x in range(width))
        finally:
            self.x.XDestroyImage(image)


def test_m04_text_focus_and_window_reuse(tmp_path):
    async def run():
        env=environment(tmp_path,"behavior.default_timeout_ms=15000\n")
        async with clients() as (client,), daemon(env,client) as (_, unique):
            caps=await exchange(client,"GetCapabilities")
            assert caps.sender==unique and caps.signature=="as" and set(caps.body[0])=={"actions","action-icons","body","body-markup","body-hyperlinks","body-images","icon-multi","sound","persistence"}
            info=await exchange(client,"GetServerInformation")
            version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
            assert info.signature == "ssss" and info.body == ["Grelot", "Thamin", version, "1.3"]
            for name in [STANDARD,CONTROL]:
                path=PATH if name==STANDARD else CONTROL_PATH
                xml=await exchange(client,"Introspect",destination=name,path=path,
                                   interface="org.freedesktop.DBus.Introspectable")
                assert f'<interface name="{name}">' in xml.body[0]
            reloaded=await exchange(client,"Reload",destination=CONTROL,path=CONTROL_PATH,interface=CONTROL)
            assert reloaded.signature=="asa{s(vv)}" and reloaded.body==[[], {}]
            malformed=await exchange(client,"Notify","s",["PRIVATE wrong signature"])
            assert malformed.error_name==ERR+"InvalidArgs"
            assert not windows()

            with X11() as x:
                keyboard=x.keyboard()
                tool("xdotool","windowactivate","--sync",str(keyboard))
                focus=tool("xdotool","getwindowfocus")
                pointer=tool("xdotool","getmouselocation","--shell")
                desktop=tool("xprop","-root","_NET_CURRENT_DESKTOP")
                managers=tool("xprop","-root","_NET_CLIENT_LIST")
                result=sp.run([BIN/"grelotctl","--json","send","CLI text"],env=env,
                              capture_output=True,text=True,timeout=3)
                assert result.returncode==0 and not result.stderr
                assert re.fullmatch(r'\{"ok":true,"result":\{"id":[1-9][0-9]*\}\}\n',result.stdout)
                first,=wait_for(mapped_windows)
                assert liveness(first)
                assert "Override Redirect State: yes" in tool("xwininfo","-id",hex(first))
                assert "_NET_WM_WINDOW_TYPE_NOTIFICATION" in tool("xprop","-id",hex(first),"_NET_WM_WINDOW_TYPE")
                assert wait_for(lambda:sum(pixel>0xaaaaaa for pixel in x.pixels(first))>40)
                tool("xdotool","key","a")
                assert wait_for(lambda:x.typed(keyboard))
                assert tool("xdotool","getwindowfocus")==focus
                assert tool("xdotool","getmouselocation","--shell")==pointer
                assert tool("xprop","-root","_NET_CURRENT_DESKTOP")==desktop
                assert tool("xprop","-root","_NET_CLIENT_LIST")==managers
                current=new_id(await notify(client,"First",body="body text"))
                second,=wait_for(lambda:[w for w in mapped_windows() if w!=first])
                pixels=wait_for(lambda: x.pixels(second) if liveness(second) else None)
                assert new_id(await notify(client,"Changed revision",replaces=current))==current
                wait_for(lambda:changed_pixels(x,second,pixels))
                assert set(windows())=={first,second}
                print(f"PRESENTATION mapped_count=2 override_redirect=true type=notification retained_focus={focus} reused_window={second}")
    asyncio.run(run())


def test_m04_wire_ownership_and_all_close_reasons(tmp_path):
    async def run():
        env=environment(tmp_path,"behavior.max_visible=1\n")
        async with clients(count=2) as (a,b), daemon(env,b) as (_,unique):
            a_log,b_log=[],[]
            capture(a,unique,a_log)
            capture(b,unique,b_log)
            primary=new_id(await notify(a,"PRIVATE initial"))
            _,=wait_for(windows)
            assert (await exchange(b,"CloseNotification","u",[primary])).error_name==ERR+"AccessDenied"
            assert (await notify(b,replaces=primary)).error_name==ERR+"AccessDenied"
            queued=new_id(await notify(a,timeout=50))
            assert len(windows())==1
            reply=await exchange(a,"CloseNotification","u",[queued])
            assert reply.message_type==MessageType.METHOD_RETURN and reply.signature==""
            async def seen(log,n):
                return len(log)>=n
            await until(lambda:seen(a_log,1))
            assert a_log==[(a.unique_name,"uu",[queued,3])]
            missing=await exchange(a,"CloseNotification","u",[queued])
            assert missing.error_name==STANDARD+".Error.UnknownNotification" and missing.signature=="" and missing.body==[]
            assert (await notify(a,replaces=queued)).error_name==ERR+"InvalidArgs"
            await bus_call(b,"GetId")
            assert not b_log

            # Leave the original ID live, but transfer mutation authority only
            # after NameOwnerChanged reports the old connection gone.
            a.disconnect()
            await a.wait_for_disconnect()
            async def transferred():
                reply=await notify(b,"PRIVATE new owner",replaces=primary)
                if reply.error_name==ERR+"AccessDenied":
                    return None
                return new_id(reply)
            assert await until(transferred)==primary
            with X11() as x:
                window,=wait_for(mapped_windows)
                tool("xdotool","mousemove","--window",str(window),"42","40","mousedown","3")
                pixels=wait_for(lambda:x.pixels(window))
                assert new_id(await notify(b,"PRIVATE replacement across press",replaces=primary))==primary
                wait_for(lambda:changed_pixels(x,window,pixels))
                tool("xdotool","mouseup","3")
                await asyncio.sleep(.08)
                assert not b_log and windows()==[window]
                tool("xdotool","click","3")
                await until(lambda:seen(b_log,1))
                assert b_log==[(b.unique_name,"uu",[primary,2])]
                assert not windows()
            expiring=new_id(await notify(b,"Expires",timeout=300))
            repeated=[]
            async def recall_after_close():
                await until(lambda:seen(b_log,2))
                repeated.append(await exchange(b,"CloseNotification","u",[expiring]))
            await recall_after_close()
            assert b_log[-1]==(b.unique_name,"uu",[expiring,1])
            assert repeated[0].signature=="" and repeated[0].body==[] and repeated[0].message_type==MessageType.ERROR
            assert len(b_log)==2
            print(f"WIRE directed={b.unique_name} reasons=3,2,1 bodyless_reply_serial={repeated[0].reply_serial} stale_press=ignored")
    asyncio.run(run())


def test_m04_render_stall_burst_and_admission_pressure(tmp_path):
    async def run():
        config="behavior.max_visible=1\nlimits.max_notifications=128\nlimits.reserved_critical_notifications=1\n"
        env=environment(tmp_path,config)
        async with clients() as (client,), daemon(env,client) as (_,unique):
            signals=[]
            capture(client,unique,signals)
            with X11() as x:
                x.grab()
                try:
                    started=time.monotonic()
                    identity=new_id(await notify(client,"PRIVATE old",timeout=800))
                    for i in range(100):
                        assert new_id(await notify(client,f"Latest revision {i}",timeout=800,replaces=identity))==identity
                    queued=[new_id(await notify(client,summary="Queued")) for _ in range(126)]
                    capacity=await notify(client)
                    assert capacity.error_name==ERR+"LimitsExceeded"
                    for pending in queued:
                        assert (await exchange(client,"CloseNotification","u",[pending])).message_type==MessageType.METHOD_RETURN
                    await asyncio.sleep(.85)
                    assert all(payload[0]!=identity for _,_,payload in signals)
                    assert len(signals)==126
                finally:
                    x.ungrab()
                released=time.monotonic()
                window,=wait_for(mapped_windows)
                assert liveness(window)
                initial=x.pixels(window)
                assert new_id(await notify(client,"Latest revision 99",timeout=800,replaces=identity))==identity
                await asyncio.sleep(.1)
                assert x.pixels(window)==initial
                async def expired():
                    return any(value==[identity,1] for _,_,value in signals)
                await until(expired)
                assert time.monotonic()-released>=.72
                assert not windows()
                displayed=new_id(await notify(client,"Visible close"))
                wait_for(mapped_windows)
                waiting=new_id(await notify(client,"Queued close"))
                count=len(signals)
                x.grab()
                try:
                    for current in [displayed,waiting]:
                        closed=await exchange(client,"CloseNotification","u",[current])
                        assert closed.message_type==MessageType.METHOD_RETURN
                    unknown=await exchange(client,"CloseNotification","u",[displayed])
                    assert unknown.message_type==MessageType.ERROR and unknown.signature==""
                    assert len(signals)==count
                finally:
                    x.ungrab()
                async def closed_batch():
                    return len(signals)==count+2
                await until(closed_batch)
                assert [payload for _,_,payload in signals[count:]]==[[displayed,3],[waiting,3]]
                assert not windows()
                print(f"STALL held_ms={int(1000*(released-started))} replacements=100 queued_closes=126 capacity_rejection=true expiry_after_release=true ordered_closes_after_unmap=true")
    asyncio.run(run())


def test_m04_default_retention_and_idle_disarm(tmp_path):
    async def run():
        env=environment(tmp_path,"behavior.default_timeout_ms=200\n")
        async with clients() as (client,), daemon(env,client) as (_,unique):
            log=[]
            capture(client,unique,log)
            ident=new_id(await notify(client,"Default duration",timeout=-1))
            wait_for(windows)
            wait_for(lambda:not windows())
            assert not log
            assert new_id(await notify(client,"Retained update",replaces=ident))==ident
            wait_for(windows)
            assert not log
            assert (await exchange(client,"CloseNotification","u",[ident])).signature==""
            wait_for(lambda:not windows())
    asyncio.run(run())


def test_m04_conflicts_and_missing_dependencies(tmp_path):
    async def run():
        env=environment(tmp_path)
        async with clients() as (client,):
            for name,other in [(STANDARD,CONTROL),(CONTROL,STANDARD)]:
                assert (await bus_call(client,"RequestName","su",[name,4])).body==[1]
                proc=await asyncio.create_subprocess_exec(BIN/"grelot",env=env,stdout=sp.PIPE,stderr=sp.PIPE)
                out,err=await asyncio.wait_for(proc.communicate(),5)
                assert proc.returncode==1 and not out and client.unique_name.encode() in err
                assert await owner(client,name)==client.unique_name and await owner(client,other) is None
                assert (await bus_call(client,"ReleaseName","s",[name])).body==[1]
                assert await owner(client,name) is None
                print(f"CONFLICT name={name} owner_preserved=true contender_exit=1")
            for override in [{"DISPLAY":":65534"},{"DBUS_SESSION_BUS_ADDRESS":"unix:path=/nonexistent-grelot-bus"}]:
                run=sp.run([BIN/"grelot"],env=env | override,timeout=5,capture_output=True)
                assert run.returncode==1 and not run.stdout
                assert await owner(client) is None and await owner(client,CONTROL) is None
    asyncio.run(run())


def test_m04_standard_activation_only(tmp_path):
    async def run():
        env=environment(tmp_path)
        with private_bus(tmp_path,env,activation=True) as (_,address):
            async with clients(address) as (client,):
                calls=await bus_call(client,"ListActivatableNames")
                assert STANDARD in calls.body[0] and CONTROL not in calls.body[0]
                reply=await exchange(client,"GetStatus",destination=CONTROL,path=CONTROL_PATH,interface=CONTROL,
                                     flags=MessageFlag.NO_AUTOSTART)
                assert reply.error_name==ERR+"NameHasNoOwner" or reply.error_name==ERR+"ServiceUnknown"
                assert await owner(client) is None and not windows()
                assert new_id(await notify(client,"Activated text"))>0
                service=await owner(client)
                assert service and await owner(client,CONTROL)==service
                wait_for(windows)
                pid=(await bus_call(client,"GetConnectionUnixProcessID","s",[service])).body[0]
                os.kill(pid,signal.SIGTERM)
                async def released():
                    return await owner(client) is None and await owner(client,CONTROL) is None
                await until(released)
                wait_for(lambda:not windows())
                print("ACTIVATION standard_started=true control_started=false both_names_released=true")
    asyncio.run(run())


def test_m04_display_and_bus_loss(tmp_path):
    async def run():
        env=environment(tmp_path)
        with private_bus(tmp_path,env) as (broker,address):
            async with clients(address) as (client,), daemon(env | {"DBUS_SESSION_BUS_ADDRESS":address},client) as (proc,_):
                new_id(await notify(client,"Bus loss"))
                wait_for(windows)
                stop(broker)
                assert await asyncio.wait_for(proc.wait(),5)==1
                wait_for(lambda:not windows())
        reader,writer=os.pipe()
        xvfb=sp.Popen(["Xvfb","-displayfd",str(writer),"-noreset","-ac","-screen","0","1024x768x24"],
                      pass_fds=(writer,),stdout=sp.DEVNULL,stderr=sp.DEVNULL)
        os.close(writer)
        try:
            with os.fdopen(reader) as fd:
                display=":"+fd.readline().strip()
            async with clients() as (client,), daemon(env | {"DISPLAY":display},client) as (proc,_):
                new_id(await notify(client,"X11 loss"))
                wait_for(lambda:windows(env | {"DISPLAY":display}))
                stop(xvfb)
                assert await asyncio.wait_for(proc.wait(),5)==1
                assert await owner(client) is None and await owner(client,CONTROL) is None
        finally:
            stop(xvfb)
        print("LOSS bus_exit=1 display_exit=1 cleanup=true")
    asyncio.run(run())



def test_m04_loss_of_each_owned_name():
    result=sp.run(["cargo","test","--locked","-p","grelot","--lib","--","--ignored","--exact",
                   "runtime::service::tests::owned_name_loss_closes_windows_and_disarms_idle_deadline","--nocapture"],
                  timeout=20,capture_output=True,text=True)
    assert result.returncode==0, result.stdout+result.stderr
    assert "1 passed" in result.stdout
    assert result.stdout.count("both_names_released=true windows_removed=true deadline_disarmed=true")==2
    print(result.stdout.strip())


def test_m04_shutdown_during_x11_stall(tmp_path):
    async def run():
        env=environment(tmp_path)
        async with clients() as (client,), daemon(env,client) as (proc,_):
            with X11() as x:
                x.grab()
                try:
                    new_id(await notify(client,"Shutdown with pending draw"))
                    proc.terminate()
                    assert await asyncio.wait_for(proc.wait(),3)==0
                    assert await owner(client) is None and await owner(client,CONTROL) is None
                finally:
                    x.ungrab()
            assert not windows()
            print("SHUTDOWN X11_grab_held=true exit=0 both_names_released=true")
    asyncio.run(run())


def test_m04_cli_uses_standard_service_alone(tmp_path):
    import json

    async def run():
        env=environment(tmp_path)
        async with clients() as (peer,):
            assert (await bus_call(peer,"RequestName","su",[STANDARD,4])).body==[1]
            assert await owner(peer,CONTROL) is None
            received=[]
            def respond(message):
                if message.message_type!=MessageType.METHOD_CALL or message.member!="Notify":
                    return None
                received.append(message)
                if message.body[3]=="Rejected":
                    return Message.new_error(message,ERR+"LimitsExceeded","PRIVATE remote details")
                return Message.new_method_return(message,"u",[71])
            peer.add_message_handler(respond)

            async def cli(summary):
                child=await asyncio.create_subprocess_exec(
                    BIN/"grelotctl","send",summary,"A plain body","--json",env=env,
                    stdout=sp.PIPE,stderr=sp.PIPE)
                out,err=await asyncio.wait_for(child.communicate(),5)
                return child.returncode,out,err

            code,out,err=await cli("Accepted")
            assert code==0 and not err
            assert json.loads(out)=={"ok":True,"result":{"id":71}}
            request,=received
            assert request.path==PATH and request.interface==STANDARD
            assert request.signature=="susssasa{sv}i"
            assert request.body==["grelotctl",0,"","Accepted","A plain body",[],{},-1]
            code,out,err=await cli("Rejected")
            assert code==1 and not out and b"PRIVATE" not in err
            assert json.loads(err)["error"]["dbus_error"]==ERR+"LimitsExceeded"
            assert (await bus_call(peer,"ReleaseName","s",[STANDARD])).body==[1]
            code,out,err=await cli("Absent")
            assert code==3 and not out and json.loads(err)["error"]["category"]=="unavailable"
            print("CLI standard_only=true foreign_peer=true remote_details=filtered service_absent_exit=3")
    asyncio.run(run())
