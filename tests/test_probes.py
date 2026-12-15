import io
import subprocess as sp
import wave
import pytest
from PIL import Image
from conftest import probe, stop, tool, wait_for


def test_f02():
    sp.run([probe("contexts")], check=True, timeout=5)


def focused():
    value = sp.run(["xdotool", "getwindowfocus"], capture_output=True, timeout=3).stdout
    return int(value or 0)


@pytest.fixture
def windows():
    children = []
    try:
        ids = []
        for label in ["first", "second"]:
            children.append(sp.Popen(["xmessage", "-title", label, "-buttons", "OK", "fixture"]))
            window = int(tool("xdotool", "search", "--sync", "--onlyvisible", "--name", f"^{label}$"))
            wait_for(lambda: focused() == window)
            ids.append(window)
        yield ids
    finally:
        for child in children:
            stop(child)


def test_f04(windows):
    before = focused()
    assert before == windows[1]
    sp.run([probe("toast")], check=True, timeout=5)
    assert focused() == before


@pytest.mark.parametrize("handoff", [False, True])
def test_f05(windows, handoff):
    def neighbors():
        return [tool("xdotool", "getwindowgeometry", "--shell", str(win)) for win in windows]
    before = neighbors()
    process = sp.Popen([probe("panel")], text=True, stdout=sp.PIPE)
    try:
        panel = int(tool("xdotool", "search", "--sync", "--onlyvisible", "--name", "^M01 panel$"))
        wait_for(lambda: focused() == panel)
        # A tiled window would fill the available tile. Its two neighbors
        # must retain their geometry throughout the interaction.
        assert before == neighbors()
        geometry = tool("xdotool", "getwindowgeometry", "--shell", str(panel))
        dims = dict(line.split("=", 1) for line in geometry.splitlines())
        assert 100 <= int(dims["WIDTH"]) <= 400 and int(dims["HEIGHT"]) < 200
        if handoff:
            tool("xdotool", "windowactivate", str(windows[0]))
        else:
            tool("xdotool", "key", "Escape")
        text, _ = process.communicate(timeout=6)
        assert process.returncode == 0
        assert ("handoff" if handoff else "restore requested") in text
        assert not handoff or "restore requested" not in text
        wait_for(lambda: focused() == windows[0 if handoff else 1])
    finally:
        stop(process)


@pytest.mark.parametrize("kind", ["PNG", "GIF", "SVG", "WAV", "corrupt"])
def test_f06(kind):
    data = io.BytesIO()
    if kind == "WAV":
        with wave.open(data, "wb") as w:
            w.setparams((1, 2, 8000, 0, "NONE", "NONE"))
            w.writeframes(b"\x41\x01" * 80)
    elif kind == "SVG":
        data.write(b'<svg xmlns="http://www.w3.org/2000/svg" width="2" height="1"><rect width="2" height="1" fill="red"/></svg>')
    elif kind == "corrupt":
        data.write(b"invalid")
    else:
        Image.new("RGB", (2, 1), "red").save(data, format=kind)
    result = sp.run([probe("decoder")], input=data.getvalue(), capture_output=True,
                    env={}, close_fds=True, timeout=2)
    if kind == "corrupt":
        assert result.returncode != 0 and not result.stdout
        assert result.stderr.strip() == b"fixture rejected"
    else:
        assert result.returncode == 0, result.stderr
        assert result.stdout.strip() == {"WAV": b"wav 80 321", "SVG": b"svg 2 1"}.get(kind, b"raster 2 1")


def test_f08():
    assert "libsqlite3.so" in tool("ldd", str(probe("storage")))
    assert "system sqlite" in tool(str(probe("storage")))

