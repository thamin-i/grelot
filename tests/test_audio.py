"""F07. Only isolated servers and null sinks. No host audio device."""
from contextlib import contextmanager
import subprocess as sp
import pytest
from conftest import wait_for, stop, probe, tool


@contextmanager
def audio_server(backend, monkeypatch, tmp_path, *, protocol=False):
    tmp_path.mkdir(mode=0o700,parents=True,exist_ok=True)
    tmp_path.chmod(0o700)
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.setenv("PULSE_SERVER", "unix:" + str(tmp_path / "pulse/native"))
    monkeypatch.setenv("PULSE_SINK", "m01")
    children = []

    def start(*args):
        process = sp.Popen(args, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        children.append(process)

    def ready():
        assert all(child.poll() is None for child in children)
        return sp.run(["pactl", "info"], capture_output=True, timeout=3).returncode == 0

    try:
        if backend == "pulseaudio":
            start("pulseaudio", "-n", "--exit-idle-time=-1", "--load=module-native-protocol-unix")
        else:
            start("pipewire")
            wait_for(lambda: (tmp_path / "pipewire-0").exists())
            start("wireplumber")
            start("pipewire-pulse")
        wait_for(ready)
        info = tool("pactl", "info")
        assert ("PipeWire" in info) == (backend == "pipewire")
        tool("pactl", "load-module", "module-null-sink", "sink_name=m01")
        wait_for(lambda: "m01" in tool("pactl", "list", "short", "sinks"))
        yield children[-1] if protocol else children[0]
    finally:
        for child in reversed(children):
            stop(child)


@pytest.mark.parametrize("backend", ["pulseaudio", "pipewire"])
def test_f07(backend, monkeypatch, tmp_path):
    with audio_server(backend,monkeypatch,tmp_path):
        result = sp.run([probe("sound")], capture_output=True, text=True, timeout=12, check=True)
        assert "started, cork and flush confirmed" in result.stdout
        wait_for(lambda: not tool("pactl", "list", "short", "sink-inputs"))
