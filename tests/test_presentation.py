"""M05 checks against independent X11 and D-Bus clients."""
import asyncio
from contextlib import contextmanager, nullcontext
import json
import os
from pathlib import Path
import re
import subprocess as sp
import time

from dbus_next import MessageType, Variant

from conftest import probe, stop, tool, wait_for
from test_delivery import (
    STANDARD, X11, clients, daemon, environment, exchange, mapped_windows, new_id,
    owner, until, windows,
)


def rectangle(window, env=None):
    info=sp.check_output(["xwininfo","-id",hex(window)],env=env,text=True,timeout=3)
    def value(key):
        return int(re.search(rf"{key}\s+(-?\d+)",info)[1])
    return value("Absolute upper-left X:"),value("Absolute upper-left Y:"),value("Width:"),value("Height:")


def move(window,x,y):
    tool("xdotool","mousemove","--window",str(window),str(x),str(y))


def click(window,x,y,button=1):
    move(window,x,y)
    tool("xdotool","click",str(button))


async def send(bus, summary="", body="", *, actions=(), hints=None, timeout=0, replaces=0):
    return new_id(await exchange(bus,"Notify","susssasa{sv}i",
                                  ["Fixture",replaces,"",summary,body,list(actions),hints or {},timeout]))


async def wait_signals(seen,n):
    async def arrived():
        return len(seen)>=n
    await until(arrived)


def listen(bus,unique):
    seen=[]
    def record(msg):
        if msg.sender==unique and msg.interface==STANDARD and msg.message_type==MessageType.SIGNAL:
            seen.append((msg.member,msg.destination,msg.body))
    bus.add_message_handler(record)
    return seen


@contextmanager
def dock():
    p=sp.Popen([probe("presentation_fixture")],stdin=sp.PIPE,stdout=sp.PIPE)
    try:
        assert int(p.stdout.readline())>0
        yield
    finally:
        p.stdin.close()
        p.stdout.close()
        try:
            p.wait(timeout=3)
        except sp.TimeoutExpired:
            stop(p)


def test_m05_two_outputs_partial_dock_and_output_loss(tmp_path):
    async def run():
        tool("xrandr","--setmonitor","LEFT","640/170x720/190+0+0","none")
        tool("xrandr","--setmonitor","RIGHT","640/170x680/190+640+40","screen")
        try:
            with dock():
                env=environment(tmp_path,'layout.output="RIGHT"\nanimation.enabled=false\n')
                async with clients() as (bus,), daemon(env,bus) as (_,unique):
                    seen=listen(bus,unique)
                    left=await send(bus,"Left",hints={"x":Variant("i",100),"y":Variant("i",60)})
                    right=await send(bus,"Right",hints={"x":Variant("i",100),"y":Variant("s","incomplete")})
                    two=wait_for(lambda: mapped_windows() if len(mapped_windows())==2 else None)
                    locations=sorted(rectangle(window) for window in two)
                    assert [(x,y,w) for x,y,w,_ in locations]==[(204,44,420),(844,56,420)]
                    left_window=next(w for w in two if rectangle(w)[0]<640)
                    right_window=next(w for w in two if w!=left_window)
                    tool("xrandr","--delmonitor","LEFT")
                    wait_for(lambda:len(mapped_windows())==2 and all(rectangle(w)[0]>=640 for w in mapped_windows()))
                    assert right_window in mapped_windows()
                    assert not seen
                    assert (await exchange(bus,"CloseNotification","u",[left])).signature==""
                    assert (await exchange(bus,"CloseNotification","u",[right])).signature==""
                    await wait_signals(seen,2)
                    assert {signal[2][0] for signal in seen}=={left,right}
                    print(f"OUTPUT left_x_y_width={locations[0][:3]} right_x_y_width={locations[1][:3]} unaffected_window_reused=true")
        finally:
            for name in ["LEFT","RIGHT"]:
                sp.run(["xrandr","--delmonitor",name],capture_output=True,timeout=3)
    asyncio.run(run())


def test_m05_width_modes_urgency_and_corner_input(tmp_path):
    async def run():
        async with clients() as (bus,):
            for mode in ["fixed","content","stack"]:
                env=environment(tmp_path, f'layout.position="bottom-left"\nlayout.width_mode="{mode}"\n'
                                            'layout.min_width=200\nlayout.max_width=600\nanimation.enabled=false\n')
                async with daemon(env,bus) as (_,unique):
                    seen=listen(bus,unique)
                    short=await send(bus,"Tiny",hints={"urgency":Variant("y",0)})
                    short_window,=wait_for(mapped_windows)
                    x,y,w,h=rectangle(short_window)
                    assert (x,y+h)==(16,704)
                    long=await send(bus,"W"*48,hints={"urgency":Variant("y",2)})
                    wait_for(lambda: len(mapped_windows())==2)
                    wait_for(lambda: all(rectangle(v)[2]>200 for v in mapped_windows() if v!=short_window))
                    widths=[rectangle(v)[2] for v in mapped_windows()]
                    if mode=="fixed":assert widths==[420,420]
                    if mode=="content":assert rectangle(short_window)[2]==200 and max(widths)>200
                    if mode=="stack":assert max(widths)==min(widths)>200
                    if mode=="fixed":
                        critical_window=next(window for window in mapped_windows() if window!=short_window)
                        with X11() as x:
                            artifact(x,critical_window,"1280-shaped.png")
                    assert (await exchange(bus,"CloseNotification","u",[long])).signature==""
                    await wait_signals(seen,1)
                    if mode=="stack":wait_for(lambda:rectangle(short_window)[2]==200)
                    # The rounded corner is outside the X input shape.
                    click(short_window,0,0,3)
                    await asyncio.sleep(.07)
                    assert len(seen)==1
                    click(short_window,20,20,3)
                    await wait_signals(seen,2)
                    assert seen[-1][2]==[short,2]
                    print(f"WIDTH mode={mode} widths={widths} corner_click_through=true")
                wait_for(lambda: not mapped_windows())
    asyncio.run(run())


def test_m05_actions_overflow_resident_and_outside_cancel(tmp_path):
    async def run():
        env=environment(tmp_path,"animation.enabled=false\n")
        async with clients(count=2) as (bus,other), daemon(env,bus) as (_,unique):
            seen,excluded=listen(bus,unique),listen(other,unique)
            actions=("default","Read","a","A","b","B","c","C","d","D","d","Duplicate","tail")
            ident=await send(bus,"Actions","Body button",actions=actions,hints={"resident":Variant("b",True)})
            window,=wait_for(mapped_windows)
            _,_,_,h=rectangle(window)
            y=h-19-14
            with X11() as display:
                def pixels():
                    return display.pixels(window, 20, 47, 105, 25)
                normal = wait_for(pixels)
                click(window, 90, y) # More after A and B
                wait_for(lambda: pixels() != normal)
                tool("xdotool", "mousemove", "20", "500", "click", "1")
                wait_for(lambda: pixels() == normal)
                assert not seen
                click(window, 90, y)
                wait_for(lambda: pixels() != normal)
                click(window, 32, 54)
                await wait_signals(seen,2)
                assert [name for name,_,_ in seen]==["ActivationToken","ActionInvoked"]
                assert seen[0][2][0]==ident and re.search(r"_TIME[1-9][0-9]*$",seen[0][2][1])
                assert seen[1][2]==[ident,"a"]
                wait_for(lambda: pixels() == normal)
                click(window, 30, 54) # title/body falls back to default action
            await wait_signals(seen,4)
            assert seen[3][2]==[ident,"default"] and not excluded
            assert window in mapped_windows()
            click(window,45,58,3)
            await wait_signals(seen,5)
            assert seen[-1][2]==[ident,2]
            print("ACTIONS directed_token_before_action=true resident_remained=true outside_cancel=true")
    asyncio.run(run())


def handler_environment(tmp_path,config,fail=False):
    env=environment(tmp_path,config)
    apps=tmp_path/"data/applications"
    apps.mkdir(parents=True,exist_ok=True)
    log=tmp_path/"handler.jsonl"
    log.unlink(missing_ok=True)
    program=tmp_path/"handler.py"
    program.write_text(f"import json,sys\nwith open({str(log)!r},'a') as f: f.write(json.dumps(sys.argv[1])+'\\n')\n")
    command="/missing-grelot-fixture" if fail else f"/usr/bin/python3 {program}"
    (apps/"m05.fixture.desktop").write_text(
        "[Desktop Entry]\nType=Application\nName=Grelot fixture\n"
        f"Exec={command} %u\nMimeType=x-scheme-handler/http;x-scheme-handler/https;\n")
    Path(env["XDG_CONFIG_HOME"],"mimeapps.list").write_text(
        "[Default Applications]\nx-scheme-handler/http=m05.fixture.desktop;\nx-scheme-handler/https=m05.fixture.desktop;\n")
    return env|{"XDG_DATA_HOME":str(apps.parent)},log


def test_m05_links_prompt_cancel_copy_and_isolated_handler(tmp_path):
    async def run():
        env,log=handler_environment(tmp_path,'links.confirmation="always"\nlinks.on_open="smart"\nanimation.enabled=false\n')
        async with clients() as (bus,), daemon(env,bus) as (_,unique):
            seen=listen(bus,unique)
            ident=await send(bus,body='<a href="https://example.test/hidden">Report</a>')
            window,=wait_for(mapped_windows)
            height=rectangle(window)[3]
            click(window,30,53)
            grown=wait_for(lambda:rectangle(window)[3] if rectangle(window)[3]>height else 0)
            assert not log.exists()
            click(window,210,grown-19-14) # Copy URL
            with X11() as x:
                assert x.clipboard()=="https://example.test/hidden"
            assert not log.exists()
            click(window,330,grown-19-14) # Cancel
            wait_for(lambda:rectangle(window)[3]==height)
            assert not log.exists() and not seen
            click(window,30,53)
            wait_for(lambda:rectangle(window)[3]==grown)
            click(window,62,grown-19-14) # Open
            wait_for(log.exists)
            assert [json.loads(line) for line in log.read_text().splitlines()]==["https://example.test/hidden"]
            await wait_signals(seen,1)
            assert seen==[("NotificationClosed",bus.unique_name,[ident,2])]
            assert not mapped_windows()

            await send(bus,body='<a href="file:///private/blocked">Report</a>',actions=("default","Open"))
            blocked,=wait_for(mapped_windows)
            click(blocked,30,53)
            await asyncio.sleep(.08)
            assert len(seen)==1 and len(log.read_text().splitlines())==1
            print("LINK prompt=always copy_launches=0 cancel_launches=0 open_launches=1 blocked_launches=0")
    asyncio.run(run())


def test_m05_expansion_and_hover_use_visible_time(tmp_path):
    async def run():
        env=environment(tmp_path,'behavior.pause_on_hover="never"\nbehavior.default_timeout_ms=550\nanimation.enabled=false\n')
        async with clients() as (bus,), daemon(env,bus) as (_,unique):
            seen=listen(bus,unique)
            ident=await send(bus,body="Scrolling text with emoji 🐱\n"*70,timeout=750)
            window,=wait_for(mapped_windows)
            _,_,w,collapsed=rectangle(window)
            assert collapsed<=320
            click(window,40,collapsed-19-14)
            grown=wait_for(lambda:rectangle(window)[3] if rectangle(window)[3]>collapsed else 0)
            assert grown<=600 and rectangle(window)[2]==w
            move(window,40,100)
            tool("xdotool","click","--repeat","80","--delay","5","5")
            await asyncio.sleep(.8)
            assert window in mapped_windows() and not seen
            click(window,40,grown-19-14)
            await wait_signals(seen,1)
            assert seen==[("NotificationClosed",bus.unique_name,[ident,1])]
            assert not mapped_windows()
            print(f"EXPANSION collapsed_height={collapsed} expanded_height={grown} held_past_initial_deadline=true")
    asyncio.run(run())


@contextmanager
def compositor():
    with X11() as x:
        proc=sp.Popen(["xcompmgr","-n"], stdout=sp.DEVNULL,stderr=sp.DEVNULL)
        try:
            wait_for(lambda:x.selection("_NET_WM_CM_S0"))
            yield
        finally:
            stop(proc)
            wait_for(lambda: not x.selection("_NET_WM_CM_S0"))


def test_m05_transition_opacity_and_progress_contract(tmp_path):
    async def run():
        async with clients() as (bus,):
            for composited in [False,True]:
                with (compositor() if composited else nullcontext()):
                    for mode in ["none","fade","slide","fade-slide"]:
                        env=environment(tmp_path,
                            f'animation.appear="{mode}"\n'
                            'animation.appear_duration_ms=500\nanimation.dismiss="none"\n'
                            'animation.slide_distance=20\nprogress.animation_duration_ms=120\n')
                        async with daemon(env,bus):
                            ident=await send(bus,"Progress",hints={"value":Variant("i",0)})
                            window,=wait_for(mapped_windows)
                            property_=tool("xprop","-id",hex(window),"_NET_WM_WINDOW_OPACITY")
                            assert ("CARDINAL" in property_)==composited
                            if composited:
                                alpha=int(property_.split("=")[1])
                                assert (alpha<4294967295)==("fade" in mode)
                            assert (rectangle(window)[0]>844)==("slide" in mode)
                            wait_for(lambda:rectangle(window)[0]==844)
                            if composited:
                                wait_for(lambda:tool("xprop","-id",hex(window),"_NET_WM_WINDOW_OPACITY").endswith("4294967295"))
                            if mode=="fade-slide":
                                with X11() as x:
                                    h=rectangle(window)[3]
                                    start=wait_for(lambda:x.pixels(window,24,h-31,240,12))
                                    for progress in [100,0,65,100]:
                                        assert await send(bus,"Progress",hints={"value":Variant("i",progress)},replaces=ident)==ident
                                    await asyncio.sleep(.22)
                                    assert x.pixels(window,24,h-31,240,12)!=start
                                    assert mapped_windows()==[window]
                                    assert await send(bus,"Progress",hints={"value":Variant("u",100)},replaces=ident)==ident
                                    wait_for(lambda:rectangle(window)[3]<h)
                            print(f"MOTION composited={composited} mode={mode} opacity_checked=true")
                        wait_for(lambda:not mapped_windows())
    asyncio.run(run())


def test_m05_hover_modes_and_stationary_arrival(tmp_path):
    async def run():
        async with clients() as (bus,):
            for mode in ["always","default-only","never"]:
                env=environment(tmp_path,
                    f'behavior.pause_on_hover="{mode}"\nbehavior.default_timeout_ms=400\nanimation.enabled=false\n')
                async with daemon(env,bus) as (_,unique):
                    seen=listen(bus,unique)
                    tool("xdotool","mousemove","900","70")
                    stationary=await send(bus,"Stationary pointer",timeout=350)
                    wait_for(mapped_windows)
                    await wait_signals(seen,1)
                    assert seen[-1][2]==[stationary,1]
                    for timeout in [-1,400]:
                        tool("xdotool","mousemove","30","300")
                        baseline=len(seen)
                        ident=await send(bus,"Deliberate hover",timeout=timeout,hints={"transient":Variant("b",True)})
                        window,=wait_for(mapped_windows)
                        move(window,40,52)
                        move(window,50,53)
                        await asyncio.sleep(.52)
                        paused=mode=="always" or mode=="default-only" and timeout==-1
                        assert (window in mapped_windows())==paused
                        assert (len(seen)==baseline)==paused
                        if paused:tool("xdotool","mousemove","30","300")
                        await wait_signals(seen,baseline+1)
                        assert seen[-1][2]==[ident,1]
                    print(f"HOVER mode={mode} stationary_paused=false checked_default_and_client=true")
    asyncio.run(run())


@contextmanager
def large_desktop(tmp_path, *, i3_extra=""):
    reader,writer=os.pipe()
    xvfb=sp.Popen(["Xvfb","-displayfd",str(writer),"-noreset","-ac","-screen","0","1920x1080x24"],
                  pass_fds=(writer,),stdout=sp.DEVNULL,stderr=sp.DEVNULL)
    os.close(writer)
    try:
        with os.fdopen(reader) as fd:display=":"+fd.readline().strip()
        profile=tmp_path/"i3-m05.conf"
        profile.write_text("# i3 config file (v4)\nfocus_follows_mouse no\nfont pango:monospace 9\n" + i3_extra)
        env=os.environ|{"DISPLAY":display}
        wm=sp.Popen(["i3","-c",str(profile)],env=env,stdout=sp.DEVNULL,stderr=sp.DEVNULL)
        try:
            def active():
                result=sp.run(["xprop","-root","_NET_SUPPORTING_WM_CHECK"],env=env,timeout=3,capture_output=True)
                return b"WINDOW" in result.stdout
            wait_for(active)
            yield env
        finally:
            stop(wm)
    finally:
        stop(xvfb)


def artifact(connection,window,name,env=None):
    from PIL import Image
    _,_,width,height=rectangle(window,env)
    pixels=wait_for(lambda:connection.pixels(window,0,0,width,height))
    rgb=bytearray()
    for pixel in pixels:
        rgb.extend(((pixel>>16)&255,(pixel>>8)&255,pixel&255))
    path=Path(os.environ["CARGO_TARGET_DIR"])/"m05"
    path.mkdir(exist_ok=True)
    Image.frombytes("RGB",(width,height),rgb).save(path/name)


def test_m05_large_desktop_corners_orders_and_solid_fallback(tmp_path):
    async def run():
        with large_desktop(tmp_path) as display, X11(display["DISPLAY"]) as x:
            def desktop_tool(*args):
                return sp.check_output(args,env=display,text=True,timeout=3).strip()
            def mapped():
                return mapped_windows(display)
            def pair():
                visible=mapped()
                return visible if len(visible)>=2 else None

            # A superseded frame may have named a window without ever mapping it.
            hidden=x.keyboard(mapped=False)
            desktop_tool("xprop","-id",hex(hidden),"-f","WM_NAME","8s","-set","WM_NAME","Grelot")
            assert hidden in windows(display)
            assert not mapped(), "an unmapped toast must not count as visible"
            keyboard=x.keyboard()
            desktop_tool("xdotool","windowactivate","--sync",str(keyboard))
            focus=desktop_tool("xdotool","getwindowfocus")
            async with clients() as (bus,):
                for corner,order in [
                    ("top-left","oldest-first"),("top-right","newest-first"),
                    ("bottom-left","urgency-first"),("bottom-right","oldest-first"),
                ]:
                    config=(f'layout.position="{corner}"\nlayout.stack_order="{order}"\n'
                            'animation.enabled=false\nprogress.show_percentage=true\ntheme.corner_radius=0\n')
                    env=environment(tmp_path,config)|{"DISPLAY":display["DISPLAY"]}
                    async with daemon(env,bus) as (_,unique):
                        seen=listen(bus,unique)
                        normal=await send(bus,"字 e\u0301 🐱 العربية □","A very long word "+"W"*64+"\nParagraph two.",
                                          hints={"urgency":Variant("y",1)})
                        first,=wait_for(mapped)
                        critical=await send(bus,"Critical sample",
                            "<b>Validated</b> <i>formatting</i> <u>and a link</u>\nParagraph e\u0301 🐱 العربية.",
                            hints={"urgency":Variant("y",2),"value":Variant("i",65)})
                        visible=wait_for(pair)
                        assert len(visible)==2 and first in visible, visible
                        second,=(w for w in visible if w!=first)
                        outer=first if order=="oldest-first" else second
                        ox,oy,ow,oh=rectangle(outer,env)
                        assert ox== (16 if corner.endswith("left") else 1484)
                        assert (oy if corner.startswith("top") else oy+oh)==(16 if corner.startswith("top") else 1064)
                        desktop_tool("xdotool","key","a")
                        assert wait_for(lambda:x.typed(keyboard))
                        assert desktop_tool("xdotool","getwindowfocus")==focus
                        if corner=="bottom-left":
                            artifact(x,outer,"1920-critical.png",env)
                        # The square fallback geometry includes the corner in the input region.
                        desktop_tool("xdotool","mousemove","--window",str(outer),"1","1","click","3")
                        await wait_signals(seen,1)
                        assert seen[-1][2]==[normal if outer==first else critical,2]
                        print(f"LARGE corner={corner} order={order} geometry={(ox,oy,ow,oh)} solid_corner=true focus_preserved=true")
                    wait_for(lambda:not mapped())
    asyncio.run(run())


def test_m05_body_fallbacks_and_usable_default(tmp_path):
    async def run():
        async with clients() as (bus,):
            for fallback in ["none","expand","dismiss"]:
                env=environment(tmp_path,
                    f'behavior.body_click_fallback="{fallback}"\nanimation.enabled=false\n')
                async with daemon(env,bus) as (_,unique):
                    seen=listen(bus,unique)
                    ident=await send(bus,"Body","Long text\n"*12)
                    window,=wait_for(mapped_windows)
                    initial=rectangle(window)
                    click(window,80,54)
                    if fallback=="dismiss":
                        await wait_signals(seen,1)
                        assert seen[-1][2]==[ident,2]
                    elif fallback=="expand":
                        wait_for(lambda:rectangle(window)[3]>initial[3])
                    else:
                        await asyncio.sleep(.06)
                        assert rectangle(window)==initial and not seen
                    if mapped_windows():
                        click(window,380,30) # independent dismiss control
                        await wait_signals(seen,1)
                        assert seen[-1][2]==[ident,2]
                    next_id=await send(bus,"Default overrides fallback","Long text\n"*12,actions=("default","Action"))
                    window,=wait_for(mapped_windows)
                    click(window,80,54)
                    await wait_signals(seen,4)
                    assert [name for name,_,_ in seen[-3:]]==["ActivationToken","ActionInvoked","NotificationClosed"]
                    assert seen[-2][2]==[next_id,"default"] and seen[-1][2]==[next_id,2]
                    print(f"BODY fallback={fallback} default_precedence=true dedicated_dismiss=true")
    asyncio.run(run())


def test_m05_detected_links_and_open_result_policies(tmp_path):
    async def run():
        async with clients() as (bus,):
            for mode,confirmation,resident,actions,fails in [
                ("keep","conditional",False,(),False),
                ("dismiss","never",False,(),False),
                ("dismiss","never",True,(),False),
                ("smart","conditional",False,("one","1","two","2","three","3","four","4"),False),
                ("dismiss","never",False,(),True),
            ]:
                config=(f'links.on_open="{mode}"\nlinks.confirmation="{confirmation}"\n'
                         'animation.enabled=false\nlayout.max_visible_actions=1\n')
                env,log=handler_environment(tmp_path,config,fail=fails)
                async with daemon(env,bus) as (proc,unique):
                    seen=listen(bus,unique)
                    hints={"resident":Variant("b",True)} if resident else {}
                    visible="(https://example.test/a_(b))."
                    body=visible if confirmation=="conditional" else '<a href="https://example.test/a_(b)">Hidden label</a>'
                    ident=await send(bus,body=body,actions=actions,hints=hints)
                    window,=wait_for(mapped_windows)
                    click(window,34,53)
                    if fails:
                        diagnostic=await asyncio.wait_for(proc.stderr.readline(),3)
                        assert b"links launch_failed" in diagnostic and not log.exists()
                    else:
                        wait_for(lambda:log.exists() and log.stat().st_size>0)
                        assert [json.loads(row) for row in log.read_text().splitlines()]==["https://example.test/a_(b)"]
                    if mode=="dismiss" and not resident and not fails:
                        await wait_signals(seen,1)
                        assert seen==[("NotificationClosed",bus.unique_name,[ident,2])]
                    else:
                        assert window in mapped_windows() and not seen
                    print(f"LINK_RESULT mode={mode} confirmation={confirmation} resident={resident} overflow={bool(actions)} failure={fails}")
                wait_for(lambda:not mapped_windows())
    asyncio.run(run())


def test_m05_reparented_i3bar_reserves_both_edges(tmp_path):
    async def run():
        for edge in ("top", "bottom"):
            case = tmp_path / edge
            case.mkdir()
            with large_desktop(case, i3_extra=f"bar {{\n position {edge}\n mode dock\n}}\n") as desktop:
                env = environment(case, f'animation.enabled=false\nlayout.position="{edge}-right"\n')
                env["DISPLAY"] = desktop["DISPLAY"]

                def x(*args):
                    return sp.check_output(args, env=env, text=True, timeout=3)

                def ready_bar():
                    tree = x("xwininfo", "-root", "-tree")
                    match = re.search(r'(0x[0-9a-f]+) "i3bar for output [^"]+"', tree)
                    if match and "IsViewable" in x("xwininfo", "-id", match[1]):
                        return int(match[1], 16)
                    return None

                bar = wait_for(ready_bar)
                assert f"0x{bar:x}" not in x("xprop", "-root", "_NET_CLIENT_LIST")
                assert "_NET_WM_WINDOW_TYPE_DOCK" in x("xprop", "-id", hex(bar), "_NET_WM_WINDOW_TYPE")
                _, bar_y, _, bar_height = rectangle(bar, env)
                async with clients() as (bus,), daemon(env, bus):
                    await send(bus, "Leave room for the i3bar")
                    toast, = wait_for(lambda: [int(window, 16) for window in re.findall(
                        r'(0x[0-9a-f]+) "Grelot":', x("xwininfo", "-root", "-tree"))
                        if "IsViewable" in x("xwininfo", "-id", window)])
                    _, toast_y, _, toast_height = rectangle(toast, env)
                    if edge == "top":
                        assert toast_y == bar_y + bar_height + 16
                    else:
                        assert toast_y + toast_height == bar_y - 16
    asyncio.run(run())
