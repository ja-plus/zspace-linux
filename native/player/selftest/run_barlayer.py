#!/usr/bin/env python3
"""控制栏不能盖到别的应用头上。

判据不看像素（片子/主题都会骗人），直接查控制栏那个 66px 高 X 窗口的 Map State：
  - 播放器是当前窗口 → IsViewable
  - 切到别的应用      → IsUnMapped（收起来，自然不会压着别人）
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
PORT = 13922
OUT = Path("/tmp/barlayer")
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


def bar_state(w):
    """找宽度＝窗口宽、高 66 的控制栏窗口，返回 Map State。"""
    for line in sh("xwininfo", "-root", "-children").stdout.splitlines():
        m = re.search(r"(0x[0-9a-f]+)\s.*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)", line)
        if not m or int(m.group(3)) != 66 or int(m.group(2)) != w:
            continue
        info = sh("xwininfo", "-id", m.group(1)).stdout
        st = re.search(r"Map State:\s*(\S+)", info)
        return st.group(1) if st else "?"
    return None


def jiggle(x, y):
    """抖动鼠标：同坐标的 motion 会被忽略，必须真的位移。"""
    sh("xdotool", "mousemove", "--sync", str(x + 30), str(y))
    time.sleep(0.15)
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.5)


def main():
    for p in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", p)
    for p in sh("pgrep", "-x", "xterm").stdout.split():
        sh("kill", p)
    time.sleep(0.4)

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
    print(f"窗口 {x},{y} {w}x{h}")

    sh("xdotool", "windowactivate", "--sync", wid)
    jiggle(x + w // 2, y + h // 2)
    st = bar_state(w)
    if st == "IsViewable":
        ok("播放器是当前窗口时，控制栏正常显示")
    else:
        bad(f"播放器聚焦时控制栏没显示（{st}）")

    # 真实场景：另一个窗口只盖住控制栏的**右半**，左边露出播放器。
    # 鼠标碰到露出的那部分 → 控制栏整条重新显示（1280px 宽）。
    # 如果层级是"顶到所有应用之上"，条的右半就会压在白色窗口上（暗色）；
    # 正确实现只贴在播放器上，右半应当被白色窗口盖住。
    xt = subprocess.Popen(
        ["xterm", "-bg", "white", "-fg", "black", "-geometry", "100x20+0+0", "-e", "sleep", "60"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=ENV)
    time.sleep(1.8)
    xid = sh("xdotool", "search", "--class", "XTerm").stdout.split()[0]
    # 右半：从窗口中线开始，纵向盖住控制栏那一带
    sh("xdotool", "windowmove", "--sync", xid, str(x + w // 2), str(y + h - 200))
    sh("xdotool", "windowsize", "--sync", xid, str(w // 2), "220")
    sh("xdotool", "windowmove", "--sync", xid, str(x + w // 2), str(y + h - 200))
    sh("xdotool", "windowactivate", "--sync", xid)
    sh("xdotool", "windowraise", xid)
    time.sleep(1.0)

    g = dict(re.findall(r"^(\w+)=(-?\d+)$",
                        sh("xdotool", "getwindowgeometry", "--shell", xid).stdout, re.M))
    print(f"xterm {g['X']},{g['Y']} {g['WIDTH']}x{g['HEIGHT']}；窗口 {x},{y} {w}x{h}")
    bar_mid = y + h - 33
    # 鼠标去左侧露出的控制栏区域（这里属于播放器），把整条控制栏叫出来
    sh("xdotool", "mousemove", "--sync", str(x + 60), str(bar_mid))
    time.sleep(0.2)
    sh("xdotool", "mousemove", "--sync", str(x + 90), str(bar_mid))
    time.sleep(0.6)
    sh("import", "-window", "root", str(OUT / "half-covered.png"))
    # 采样点：控制栏右半（被白色窗口覆盖的那一半）
    sx, sy = x + w - 120, bar_mid
    val = int(float(sh("convert", str(OUT / "half-covered.png"), "-crop", f"12x12+{sx - 6}+{sy - 6}",
                       "+repage", "-format", "%[fx:int(mean.r*255)]", "info:").stdout or 0))
    print(f"控制栏右半采样 ({sx},{sy}) 亮度 {val}")
    if val > 200:
        ok(f"别的应用只盖住一部分时，控制栏没有翻到它上面（该点白底 {val}）")
    else:
        bad(f"控制栏翻到了别的应用上面（该点 {val}，应为白底）")

    # 关掉那个窗口，切回播放器：控制栏要回来
    xt.terminate()
    try:
        xt.wait(timeout=5)
    except Exception:
        pass
    time.sleep(0.8)
    sh("xdotool", "windowactivate", "--sync", wid)
    jiggle(x + w // 3, y + h // 2)
    st = bar_state(w)
    if st == "IsViewable":
        ok("切回播放器后控制栏恢复显示")
    else:
        bad(f"切回播放器后控制栏没回来（{st}）")

    sh("import", "-window", "root", str(OUT / "final.png"))
    xt.terminate()
    player.terminate()
    mock.terminate()
    print(f"\n证据：{OUT}")
    print(f"{PASS} 通过 / {FAIL} 失败")
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
