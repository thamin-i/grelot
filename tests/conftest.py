import os
import subprocess as sp
import time
from pathlib import Path
import pytest


def wait_for(predicate, seconds=8):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := predicate():
            return result
        time.sleep(0.025)
    raise AssertionError(f"fixture readiness timed out after {seconds}s")


def stop(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=3)
        except sp.TimeoutExpired:
            child.kill()
            child.wait()


def tool(*command):
    return sp.check_output(command, text=True, timeout=4).strip()


@pytest.fixture(scope="session", autouse=True)
def desktop():
    if os.getenv("GRELOT_M01_ISOLATED") != "1":
        pytest.fail("Run scripts/session inside a disposable test container")
    assert "I3SOCK" not in os.environ
    assert Path.home().stat().st_mode & 0o777 == 0o700
    config = Path.home() / "i3.conf"
    config.write_text("# i3 config file (v4)\nfont pango:monospace 9\n")
    wm = sp.Popen(["i3", "-c", str(config)])
    try:
        wait_for(lambda: "_NET_SUPPORTING_WM_CHECK" in tool("xprop", "-root", "_NET_SUPPORTED"))
        assert wm.poll() is None
        yield
    finally:
        stop(wm)


def probe(name):
    return Path(os.environ["CARGO_TARGET_DIR"]) / "debug" / "examples" / name

