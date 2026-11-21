#!/usr/bin/env python3
"""控制栏自动收起：点过画面之后必须收（以前暂停时永远不收）。

判据不看画面颜色（片子暗的时候会误判），直接看控制栏那个 X 窗口的
Map State —— 它是 66px 高的 override-redirect 窗口，收起=IsUnMapped。
"""
import json
import re
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "target/release/zspace-player"
MEDIA = ROOT / "selftest/media"
PORT = 13910
OUT = Path("/tmp/barhide")
OUT.mkdir(exist_ok=True)
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin"}

PASS = FAIL = 0


def ok(m):
    global PASS
    PASS += 1
    print(f"[PASS] {m}")


def bad(m):
    global FAIL
    FAIL += 1
    print(f"[FAIL] {m}")


def sh(*c):
    return subprocess.run(c, capture_output=True, text=True, env=ENV)


def geo():
    w = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()[0]
    d = dict(re.findall(r"^(\w+)=(-?\d+)$", sh("xdotool", "getwindowgeometry", "--shell", w).stdout, re.M))
    return w, int(d["X"]), int(d["Y"]), int(d["WIDTH"]), int(d["HEIGHT"])


def bar_state(w, win_h):
    """找宽度＝窗口宽、高 66 的那个窗口，返回它的 Map State。"""
    tree = sh("xwininfo", "-root", "-children").stdout
    for line in tree.splitlines():
        m = re.search(r"(0x[0-9a-f]+)\s.*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)", line)
        if not m:
            continue
        if int(m.group(3)) != 66 or int(m.group(2)) != w:
            continue
        wid = m.group(1)
        info = sh("xwininfo", "-id", wid).stdout
        st = re.search(r"Map State:\s*(\S+)", info)
        return st.group(1) if st else "?"
    return None


def click(x, y, wait=0.4):
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.15)
    sh("xdotool", "click", "1")
    time.sleep(wait)


def main():
    for p in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", p)
    time.sleep(0.3)
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
         "--media", "multitrack.mkv", "--port", str(PORT), "--close-after", "120",
         "--log", str(OUT / "mock.jsonl")],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    time.sleep(1.4)
    enc = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                        separators=(",", ":")))
    player = subprocess.Popen([str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
                              stdout=subprocess.DEVNULL, stderr=open(OUT / "player.log", "w"), env=ENV)
    time.sleep(5)

    wid, x, y, w, h = geo()
    cx, cy = x + w // 2, y + h // 2
    print(f"窗口 {x},{y} {w}x{h}")

    def check(tag, expect_hidden, note=""):
        st = bar_state(w, h)
        hidden = st == "IsUnMapped"
        vis = st in ("IsViewable", "IsUnviewable")
        if expect_hidden and hidden:
            ok(f"{tag}：控制栏已收起{note}")
        elif not expect_hidden and vis:
            ok(f"{tag}：控制栏显示中{note}")
        else:
            bad(f"{tag}：期望{'收起' if expect_hidden else '显示'}，实际 {st}")

    # 1) 播放中：点画面 → 3 秒后收起
    click(cx, cy, 0.6)
    check("播放中点画面（立刻）", False)
    time.sleep(3.6)
    check("播放中点画面 3.6s 后", True)

    # 2) 鼠标动一下 → 立刻回来
    sh("xdotool", "mousemove", "--sync", str(cx + 6), str(cy))
    time.sleep(0.4)
    check("鼠标移动后", False)

    # 3) 暂停：点画面也要收（这条是这次改的重点，以前永远不收）
    sh("xdotool", "key", "--window", wid, "space")
    time.sleep(0.8)
    click(cx, cy, 0.6)
    time.sleep(3.6)
    check("暂停时点画面 3.6s 后", True, "（以前这里会一直显示）")

    # 4) 再点一下 → 又亮起来，然后继续收
    click(cx, cy, 0.5)
    check("暂停时再点一下（立刻）", False)
    time.sleep(3.6)
    check("再等 3.6s", True)

    # 5) 恢复播放，鼠标停在画面上不动 → 仍然收
    sh("xdotool", "key", "--window", wid, "space")
    time.sleep(0.5)
    sh("xdotool", "mousemove", "--sync", str(cx + 20), str(cy + 10))
    time.sleep(0.4)
    check("恢复播放 + 鼠标动", False)
    time.sleep(3.8)
    check("恢复播放后静止 3.8s", True)

    sh("import", "-window", "root", str(OUT / "final.png"))
    print(f"\n证据：{OUT}")
    print(f"{PASS} 通过 / {FAIL} 失败")
    player.terminate()
    mock.terminate()
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
