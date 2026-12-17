"""M06 live desktop probes and private protocol checks using synthetic media."""
import asyncio
from collections import Counter
import os
from pathlib import Path
import struct
import subprocess as sp
import wave

from dbus_next import Variant, MessageType
from PIL import Image, ImageDraw
import pytest
from conftest import wait_for, tool
from test_delivery import BIN, X11, clients, daemon, environment, exchange, mapped_windows, new_id, note, until


def synth_wav(path, rate=16_000, seconds=1, amplitude=12_000, channels=1, period=32):
    values = (amplitude if i % period < period // 2 else -amplitude for i in range(round(rate*seconds)))
    with wave.open(str(path), "wb") as w:
        w.setparams((channels, 2, rate, 0, "NONE", "not compressed"))
        w.writeframes(b"".join(struct.pack("<h", s)*channels for s in values))
    return path


def variant(value):
    return Variant("s", str(value))


def png(path, color, size=(64, 32)):
    path.parent.mkdir(parents=True, exist_ok=True)
    Image.new("RGB", size, tuple(color.to_bytes(3,"big"))).save(path)
    return path


def raw(color, valid=True, alpha=False):
    channels = 4 if alpha else 3
    pixel = color.to_bytes(3, "big") + (b"\x80" if alpha else b"")
    row = pixel*8
    pixels = (row+b"\x07\x08")*3+row
    return Variant("(iiibiiay)", [8, 4, len(row)+2 if valid else 1, alpha, 8, channels, pixels])


async def send(client, *, id=0, icon="", hints=None, body="", actions=None, label="Media fixtures"):
    parts = note(label, replaces=id, hints=hints, body=body)
    parts[0] = "Sample app"
    parts[2] = str(icon)
    parts[5] = actions or []
    return new_id(await exchange(client, "Notify", "susssasa{sv}i", parts))


async def close(client, id):
    assert (await exchange(client,"CloseNotification","u",[id])).message_type == MessageType.METHOD_RETURN


def backdrop(tmp, profile="multi", extra=""):
    env = environment(tmp, f'behavior.icon_mode="{profile}"\nanimation.enabled=false\n'+extra)
    env.update(XDG_DATA_HOME=str(tmp/"data"), XDG_DATA_DIRS=str(tmp/"system"))
    return env


def colors(x11, window):
    info = tool("xwininfo", "-id", hex(window))
    dims = dict(line.strip().split(": ", 1) for line in info.splitlines()
                if line.strip().startswith(("Width: ", "Height: ")))
    w, h = int(dims["Width"]), int(dims["Height"])
    pixels = x11.pixels(window, 0, 0, w, h)
    return Counter(p & 0xFFFFFF for p in pixels)


async def observe(x11, expected, threshold=5):
    async def found():
        wins = mapped_windows()
        return wins[0] if len(wins) == 1 and colors(x11, wins[0])[expected] >= threshold else None
    return await until(found)


def test_m06_live_image_sources(tmp_path):
    env = backdrop(tmp_path, extra="layout.icon_size=40\n")
    config = Path(env["XDG_CONFIG_HOME"])/"gtk-4.0"
    config.mkdir()
    (config/"settings.ini").write_text("[Settings]\ngtk-icon-theme-name=Cycle\n")
    icons = tmp_path/"data/icons"
    for name, inherits in [("Cycle","Parent"),("Parent","Cycle"),("hicolor","")]:
        theme = icons/name
        theme.mkdir(parents=True)
        (theme/"index.theme").write_text(
            f"[Icon Theme]\nInherits={inherits}\nDirectories=16x16,40x40\n"
            "[16x16]\nSize=16\nType=Fixed\n[40x40]\nSize=40\nType=Fixed\n")
    red, green, blue, amber, indigo, pink, gold, action, inline = (
        0xEF2601,0x06DA03,0x1229EF,0xEF8C03,0x7C08E5,0xF11486,0xDFE604,0x09BBBB,0xEE7700)
    png(icons/"Parent/16x16/from-theme.png", 0xC300C3)
    png(icons/"Parent/40x40/from-theme.png", indigo)
    png(icons/"hicolor/40x40/from-desktop.png", gold)
    png(icons/"hicolor/16x16/action-colour.png", action, (16,16))
    desktop = tmp_path/"data/applications"
    desktop.mkdir()
    (desktop/"fixture.desktop").write_text("[Desktop Entry]\nType=Application\nIcon=from-desktop\n")
    a = png(tmp_path/"canonical.png", blue)
    b = png(tmp_path/"legacy.png", amber)
    img = png(tmp_path/"body.png", inline, (400,200))
    broken = tmp_path/"PRIVATE-broken.png"
    broken.write_bytes(b"synthetic corrupt data")

    async def run():
        with X11() as x11:
            async with clients() as (client,), daemon(env, client):
                hints = {"image-data":raw(red),"image_data":raw(green),
                         "image-path":variant(a.as_uri()),"image_path":variant(b),
                         "icon_data":raw(pink),"desktop-entry":variant("fixture")}
                id = 0
                wins = []
                for key, color in zip(["image-data","image_data","image-path","image_path",
                                      "app_icon","icon_data","desktop-entry"],
                                      [red,green,blue,amber,indigo,pink,gold]):
                    icon = "from-theme" if "icon_data" in hints and key != "icon_data" else ""
                    id = await send(client,id=id,icon=icon,hints=hints)
                    win = await observe(x11,color)
                    wins.append(win)
                    if key=="image-path":
                        assert colors(x11,win)[blue] == 40*20
                    hints.pop(key,None)
                assert len(set(wins)) == 1
                await send(client,id=id,hints={"image-data":raw(red,valid=False),
                    "image-path":variant(broken),"image_path":variant(b),"action-icons":Variant("b",True)},
                    body=f'<img src="{img.as_uri()}" alt="Synthetic inline"/>',
                    actions=["action-colour","Accessible label","missing-icon","Keep text"])
                win = await observe(x11,amber)
                await observe(x11,action)
                await observe(x11,inline,1000)
                assert 1000 <= colors(x11,win)[inline] <= 20_000
                await send(client,id=id,hints={"image_data":raw(green,alpha=True)}, body="Alpha sample")
                await asyncio.sleep(.2)
                assert colors(x11,win)[green] == 0
                await close(client,id)
    asyncio.run(run())
    print("M06 image precedence=7 main=40x20 inline<=200x100 action=real theme=inheritance/cycle/hicolor")


def animated(path, count=2):
    if count==2:
        first=Image.new("RGB",(32,32),(225,10,17))
        second=first.copy()
        ImageDraw.Draw(second).rectangle((16,0,31,31),fill=(5,215,8))
        first.save(path,save_all=True,append_images=[second],duration=[10,230],loop=0,disposal=[1,1])
    else:
        frames=[Image.new("RGB",(8,8),(255,i,255-i)) for i in range(count)]
        frames[0].save(path,save_all=True,append_images=frames[1:],duration=20,loop=0)
    return path


@pytest.mark.parametrize("profile",["multi","static"])
def test_m06_live_gif_profiles(tmp_path, profile):
    image = animated(tmp_path/"animate.gif")
    too_many = animated(tmp_path/"too-many.gif",121)
    marker = png(tmp_path/"fallback.png",0x2288FF)
    async def run():
        with X11() as x11:
            async with clients() as (client,), daemon(backdrop(tmp_path,profile),client):
                caps=(await exchange(client,"GetCapabilities")).body[0]
                assert [c for c in caps if c.startswith("icon-")] == ["icon-"+profile]
                id=await send(client,icon=image)
                window=await observe(x11,0xE10A11)
                if profile=="multi":
                    await observe(x11,0x05D708)
                else:
                    await asyncio.sleep(.32)
                    assert colors(x11,window)[0x05D708]==0
                await send(client,id=id,hints={"image-path":variant(too_many)},icon=marker)
                await observe(x11,0x2288FF)
                await close(client,id)
    asyncio.run(run())
    print(f"M06 GIF over D-Bus profile={profile} composition=two-colour frame-limit=121-rejected")


def request(data, kind=1, multi=1, w=200, h=100):
    return struct.pack("<4sBBHHI",b"GRL1",kind,multi if kind==1 else 0,
                       w if kind==1 else 0,h if kind==1 else 0,len(data))+data


def decode(data, **options):
    result = sp.run([BIN/"grelot","--decode-media-v1"], env={}, input=request(data, **options),
                    capture_output=True, timeout=5)
    assert result.stdout.startswith(b"GRL1RDY0")
    result.stdout = result.stdout[8:]
    return result


def image_frames(reply):
    assert reply.returncode==0 and not reply.stderr
    magic,kind,_,w,h,n=struct.unpack_from("<4sBBHHI",reply.stdout)
    assert (magic,kind)==(b"GRL1",1)
    size=w*h*4
    assert len(reply.stdout)==14+n*(4+size)
    return (w,h), [(struct.unpack_from("<I",reply.stdout,j)[0],reply.stdout[j+4:j+4+size])
                   for j in range(14,len(reply.stdout),4+size)]


def test_m06_decoder_formats_and_structure_limits(tmp_path):
    gif=animated(tmp_path/"two.gif").read_bytes()
    dims, frames=image_frames(decode(gif))
    assert dims==(32,32) and [time for time,_ in frames]==[20,230]
    assert frames[0][1][:4]==bytes([225,10,17,255])
    assert frames[1][1][:4]==bytes([225,10,17,255])
    assert frames[1][1][31*4:32*4]==bytes([5,215,8,255])
    gce=gif.index(b"\x21\xf9\x04")
    assert [time for time,_ in image_frames(decode(gif[:gce]+gif[gce+8:]))[1]]==[100,230]
    assert len(image_frames(decode(gif,multi=0))[1])==1
    assert len(image_frames(decode(animated(tmp_path/"120.gif",120).read_bytes()))[1])==120
    assert decode(animated(tmp_path/"121.gif",121).read_bytes()).returncode!=0
    for n in (64,65):
        gif_canvas=bytearray(animated(tmp_path/"canvas.gif",n).read_bytes())
        struct.pack_into("<HH",gif_canvas,6,1000,1000)
        assert (decode(bytes(gif_canvas),multi=0).returncode==0)==(n==64)
    exact=png(tmp_path/"exact.png",0x157ADC,(2048,1024))
    dims,frames=image_frames(decode(exact.read_bytes(),w=2048,h=1024))
    assert dims==(2048,1024) and len(frames[0][1])==8*1024*1024
    over=png(tmp_path/"over.png",0x157ADC,(2048,1025))
    assert decode(over.read_bytes(),w=2048,h=1025).returncode!=0
    canvas=png(tmp_path/"canvas.png",0x157ADC,(4096,1024))
    assert image_frames(decode(canvas.read_bytes()))[0]==(200,50)
    for size in [(4097,1),(4096,1025)]:
        path=png(tmp_path/"canvas-over.png",0x157ADC,size)
        assert decode(path.read_bytes()).returncode!=0
    jpeg=tmp_path/"fixture.jpg"
    Image.new("RGB",(400,50),(20,120,240)).save(jpeg,quality=100)
    dims,frames=image_frames(decode(jpeg.read_bytes()))
    assert dims==(200,25) and all(abs(a-b)<=3 for a,b in zip(frames[0][1][:4],[20,120,240,255]))
    svg=b'<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32">%s</svg>'
    shape=b'<rect width="64" height="32" fill="#2277ee" opacity=".5"/>'
    dims,frames=image_frames(decode(svg%shape))
    assert dims==(64,32) and all(abs(a-b)<=2 for a,b in zip(frames[0][1][:4],[34,119,238,128]))
    for levels in (62,63):
        reply=decode(svg%(b"<g>"*levels+shape+b"</g>"*levels))
        assert (reply.returncode==0)==(levels==62)
    for payload in [svg%b'<image href="file:///PRIVATE-image"/>',
                    svg%b'<use href="https://invalid.example/PRIVATE.svg#id"/>',
                    svg%b'<style>@import "PRIVATE.css";</style>',b"\x89PNG\r\n\x1a\n"]:
        rejected=decode(payload)
        assert rejected.returncode!=0 and not rejected.stdout and not rejected.stderr
    for rate,channels,seconds,allowed in [
        (8000,1,5,True),(48000,2,5,True),(48_001,1,1,False),
        (7999,1,1,False),(8000,3,1,False),(8000,1,5+1/8000,False),
    ]:
        media=synth_wav(tmp_path/"limits.wav",rate,seconds,channels=channels).read_bytes()
        reply=decode(media,kind=2)
        assert (reply.returncode==0)==allowed
        if allowed:
            tag,kind,actual_channels,actual_rate,n=struct.unpack_from("<4sBBII",reply.stdout)
            assert (tag,kind,actual_channels,actual_rate,n)==(b"GRL1",2,channels,rate,round(rate*seconds))
            assert len(reply.stdout)==14+2*channels*n
    ogg=Path("tests/fixtures/m06-tone.ogg").read_bytes()
    assert decode(ogg,kind=2).returncode==0
    assert decode(ogg[:-1],kind=2).returncode!=0
    no_env=sp.run([BIN/"grelot","--decode-media-v1"],env={"PRIVATE_MARKER":"1"},input=request(gif),
                  capture_output=True,timeout=5)
    assert no_env.returncode!=0 and not no_env.stdout and not no_env.stderr
    with (tmp_path/"PRIVATE-descriptor").open("w") as inherited:
        child=sp.Popen([BIN/"grelot","--decode-media-v1"],env={},stdin=sp.PIPE,
                       stdout=sp.PIPE,stderr=sp.PIPE, pass_fds=(inherited.fileno(),))
        try:
            def confined():
                status=Path(f"/proc/{child.pid}/status").read_text()
                return status if "Seccomp:\t2" in status and "NoNewPrivs:\t1" in status and \
                    not Path(f"/proc/{child.pid}/fd/{inherited.fileno()}").exists() else None
            vm=wait_for(confined,3)
            assert "Max address space         268435456" in Path(f"/proc/{child.pid}/limits").read_text()
            assert child.stdout.read(8) == b"GRL1RDY0"
            stdout,stderr=child.communicate(request(gif),timeout=4)
            assert child.returncode==0 and stdout.startswith(b"GRL1") and not stderr
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
    print("M06 private formats JPEG/SVG/GIF/WAV/Ogg; frame timing=20/100/230ms; caps=120 frames and 5s PCM")
    print("M06 child VmSize",next(line.split(":",1)[1].strip() for line in vm.splitlines() if line.startswith("VmSize:")))



def inputs():
    import json
    return json.loads(tool("pactl","-f","json","list","sink-inputs"))


async def streams(count):
    async def found():
        current=inputs()
        return (True,current) if len(current)==count else None
    try:
        return (await until(found))[1]
    except AssertionError:
        print("M06 stream count",count,"observed",[(v.get("index"),v.get("corked"),v.get("buffer_latency_usec")) for v in inputs()])
        raise


def monitor():
    from contextlib import contextmanager
    import array
    from conftest import stop

    @contextmanager
    def capture():
        child=sp.Popen(["parec","--device=m01.monitor","--raw","--format=s16le","--rate=16000",
                        "--channels=1","--latency-msec=20"],stdout=sp.PIPE,stderr=sp.DEVNULL)
        try:
            fd=child.stdout.fileno()
            os.set_blocking(fd,False)
            wait_for(lambda: "parec" in tool("pactl","list","source-outputs"))
            captured=bytearray()
            def peak():
                highest=0
                while True:
                    try:
                        data=os.read(fd,32768)
                    except BlockingIOError:
                        break
                    if not data:
                        break
                    samples=array.array("h",data)
                    level=max(map(abs,samples),default=0)
                    highest=max(highest,level)
                    if level:
                        captured.extend(data[:64_000-len(captured)])
                return highest
            peak.captured=captured
            yield peak
        finally:
            stop(child)
            child.stdout.close()
    return capture()


def named_fixture(env, wav, name):
    theme=Path(env["XDG_DATA_HOME"])/"sounds/freedesktop"
    directory=theme/"stereo"
    directory.mkdir(parents=True,exist_ok=True)
    (theme/"index.theme").write_text("[Sound Theme]\nDirectories=stereo\n[stereo]\nOutputProfile=stereo\n")
    target=directory/f"{name}.wav"
    target.write_bytes(wav.read_bytes())
    return target


@pytest.mark.parametrize("backend",["pulseaudio","pipewire"])
def test_m06_live_playback_capture_mute_and_reconnect(tmp_path, monkeypatch, backend):
    from test_audio import audio_server
    runtime=tmp_path/"pulse-test"
    tone=synth_wav(tmp_path/"PRIVATE-wave.wav",seconds=3)
    ogg=Path("tests/fixtures/m06-tone.ogg").resolve()
    broken=tmp_path/"PRIVATE-corrupt.audio"
    broken.write_bytes(b"synthetic unreadable audio")
    captured=[]
    async def run():
        with audio_server(backend,monkeypatch,runtime):
            env=backdrop(tmp_path)
            named_fixture(env,tone,"fixture-event")
            before=tool("pactl","get-sink-volume","m01")
            gain_config=[0.0,0.75,1.0]
            async with clients() as (client,):
                for gain in gain_config:
                    env=backdrop(tmp_path,extra=f"sound.volume={gain}\n")
                    with monitor() as peak:
                        async with daemon(env,client):
                            await asyncio.sleep(.2)
                            peak()
                            id=await send(client,hints={"sound-file":variant(tone)})
                            if gain==0:
                                await asyncio.sleep(.35)
                                assert not inputs() and peak()==0
                            else:
                                props=(await streams(1))[0]["properties"]
                                assert props["media.name"]=="Notification"
                                assert all("PRIVATE" not in str(value) and "Sample app" not in str(value)
                                           and "Media fixtures" not in str(value) for value in props.values())
                                async def sample():
                                    return peak() or None
                                level=await until(sample)
                                await asyncio.sleep(.15)
                                level=max(level,peak())
                                captured.append(level)
                                assert .7*12000*gain < level < 1.5*12000*gain
                                capture_path=Path(os.environ["CARGO_TARGET_DIR"])/f"m06-{backend}-gain-{gain}.wav"
                                with wave.open(str(capture_path),"wb") as w:
                                    w.setparams((1,2,16000,0,"NONE","not compressed"))
                                    w.writeframes(peak.captured)
                            await close(client,id)
                            await streams(0)
            assert .68 < captured[0]/captured[1] < .82
            assert tool("pactl","get-sink-volume","m01")==before

        # Keep the daemon and client alive across a server restart.
        async with clients() as (client,):
            with audio_server(backend,monkeypatch,runtime):
                env=backdrop(tmp_path)
                running=daemon(env,client)
                await running.__aenter__()
                try:
                    await asyncio.sleep(.3)
                    with monitor() as peak:
                        async def audible():
                            return peak() > 400
                        id=await send(client,hints={"sound-file":variant(ogg)})
                        await until(audible)
                        await close(client,id)
                        await streams(0)
                        await asyncio.sleep(.18)
                        peak()
                        id=await send(client,hints={"sound-file":variant(broken),"sound-name":variant("fixture-event")})
                        await until(audible)
                        tool("pactl","set-sink-mute","m01","1")
                        await streams(0)
                        assert tool("pactl","get-sink-mute","m01").endswith("yes")
                        await asyncio.sleep(.16)
                        await send(client,id=id,hints={"sound-file":variant(tone)})
                        await asyncio.sleep(.25)
                        assert not inputs()
                        tool("pactl","set-sink-mute","m01","0")
                        await asyncio.sleep(.24)
                        assert not inputs()
                        id=await send(client,hints={"sound-file":variant(tone)})
                        await streams(1)
                except BaseException:
                    await running.__aexit__(None,None,None)
                    raise
            try:
                id_down=await send(client,hints={"sound-file":variant(tone)})
                assert id_down!=id
                assert len(mapped_windows())>=1
                with audio_server(backend,monkeypatch,runtime):
                    await asyncio.sleep(.65)
                    assert not inputs()
                    id_new=await send(client,hints={"sound-file":variant(tone.as_uri())})
                    await streams(1)
                    await close(client,id_new)
                    await streams(0)
                    assert tool("pactl","get-sink-mute","m01").endswith("no")
            finally:
                await running.__aexit__(None,None,None)
    asyncio.run(run())
    print(f"M06 {backend} WAV+Ogg+name captured; gains 0/.75/1 peaks={captured}; mute, close and reconnect")


def test_m06_live_sound_selection_and_replacement(tmp_path, monkeypatch):
    from test_audio import audio_server
    a=synth_wav(tmp_path/"first.wav",seconds=3)
    b=synth_wav(tmp_path/"second.wav",seconds=3,amplitude=8000)
    broken=tmp_path/"PRIVATE-invalid.wav"
    broken.write_bytes(b"invalid")
    def sound(path=a,urgency=1,**extra):
        return {"sound-file":variant(path),"urgency":Variant("y",urgency),**extra}

    async def index():
        return (await streams(1))[0]["index"]

    async def changed(prior):
        async def other():
            current=inputs()
            return current[0]["index"] if len(current)==1 and current[0]["index"]!=prior else None
        return await until(other)

    async def silent():
        await asyncio.sleep(.2)
        assert not inputs()

    async def run():
        with audio_server("pulseaudio",monkeypatch,tmp_path/"audio"):
            async with clients() as (client,):
                env=backdrop(tmp_path)
                event=named_fixture(env,b,"named")
                event.with_name("disabled.disabled").touch()
                for policy in ["changed","never","always","cooldown"]:
                    env=backdrop(tmp_path,extra=f'sound.on_replace="{policy}"\n')
                    with monitor() as peak:
                        async with daemon(env,client):
                            await asyncio.sleep(.23)
                            id=await send(client,hints=sound())
                            first=await index()
                            async def audible():
                                return peak() > 400
                            await until(audible)
                            await asyncio.sleep(.075)
                            await send(client,id=id,hints=sound(value=Variant("i",39)))
                            if policy=="always":
                                first=await changed(first)
                            else:
                                await asyncio.sleep(.15)
                                assert await index()==first, policy
                            await send(client,id=id,hints=sound(b))
                            if policy in ("changed","always"):
                                first=await changed(first)
                            else:
                                await asyncio.sleep(.15)
                                assert await index()==first, policy
                            await send(client,id=id,hints=sound(b,2))
                            if policy=="never":
                                await asyncio.sleep(.15)
                                assert await index()==first, policy
                            else:
                                await changed(first)
                            await send(client,id=id,hints=sound(b,2,**{"suppress-sound":Variant("b",True)}))
                            await streams(0)
                            await close(client,id)
                            fresh=await send(client,hints=sound())
                            await streams(1)
                            await close(client,fresh)
                            await streams(0)
                for mode in ("sender","urgency","off"):
                    config=f'sound.mode="{mode}"\nsound.normal="named"\nsound.critical="named"\n'
                    env=backdrop(tmp_path,extra=config)
                    async with daemon(env,client):
                        await asyncio.sleep(.23)
                        for urgency in [0,1,2]:
                            id=await send(client,hints={"urgency":Variant("y",urgency)})
                            if mode=="urgency" and urgency in (1,2):
                                await streams(1)
                            else:
                                await silent()
                            await close(client,id)
                            await streams(0)
                        id=await send(client,hints={"sound-file":variant(broken),"sound-name":variant("disabled")})
                        await silent()
                        await close(client,id)
                        id=await send(client,hints=sound())
                        if mode=="off":
                            await silent()
                        else:
                            await streams(1)
                        await close(client,id)
                        await streams(0)
    asyncio.run(run())
    print("M06 sound selection sender/urgency/off, disabled, low/normal/critical; replacement changed/never/always/cooldown")


@pytest.mark.parametrize("backend",["pulseaudio","pipewire"])
def test_m06_scoped_stop_and_stream_limit(tmp_path, monkeypatch, backend):
    from test_audio import audio_server
    from conftest import probe
    with audio_server(backend,monkeypatch,tmp_path/"audio"), monitor():
        output=sp.check_output([probe("media_playback")],timeout=9,text=True)
        assert "scoped stop, same-ID teardown and stop-all confirmed" in output
        wait_for(lambda: not inputs())
        print(backend,output.strip())


def test_m06_mixed_burst_preserves_text_and_rejects_stale_results(tmp_path, monkeypatch):
    from random import Random
    from test_audio import audio_server
    large=tmp_path/"large.png"
    Image.frombytes("RGB",(2048,1024),Random(42).randbytes(2048*1024*3)).save(large,compress_level=0)
    wav=synth_wav(tmp_path/"tone.wav",seconds=3)
    body=f'<img src="{large.as_uri()}" alt="Inline alternative"/>'*42
    async def run():
        with audio_server("pulseaudio",monkeypatch,tmp_path/"audio"):
            env=backdrop(tmp_path)
            with X11() as x11:
                async with clients() as (client,), daemon(env,client) as (proc,_):
                    await asyncio.sleep(.2)
                    peak=0
                    async def sample():
                        nonlocal peak
                        while True:
                            pids=set()
                            for path in Path(f"/proc/{proc.pid}/task").glob("*/children"):
                                with suppress(FileNotFoundError):
                                    pids.update(path.read_text().split())
                            peak=max(peak,len(pids))
                            await asyncio.sleep(.003)
                    from contextlib import suppress
                    sampling=asyncio.create_task(sample())
                    id=await send(client,icon=large,body=body,hints={"sound-file":variant(wav)})
                    other=await send(client,icon=large,body="Usable during decoding")
                    await asyncio.sleep(.12)
                    await send(client,id=id,hints={"image-data":raw(0xDB3209)},body="Current revision")
                    await close(client,other)
                    win=await observe(x11,0xDB3209)
                    await asyncio.sleep(.35)
                    assert colors(x11,win)[0xDB3209]>=16
                    await close(client,id)
                    await streams(0)
                    assert 0<peak<=2
                    sampling.cancel()
                    with suppress(asyncio.CancelledError):
                        await sampling
                    recovered=await send(client,hints={"sound-file":variant(wav),"image-data":raw(0x02AE50)})
                    await observe(x11,0x02AE50)
                    await streams(1)
                    await close(client,recovered)
                    await streams(0)
                    peak_rss=next(line.split(":",1)[1].strip()
                        for line in Path(f"/proc/{proc.pid}/status").read_text().splitlines() if line.startswith("VmHWM:"))
                    print(f"M06 mixed burst peak children={peak} daemon VmHWM={peak_rss}; replacement, close and recovery")
    asyncio.run(run())
