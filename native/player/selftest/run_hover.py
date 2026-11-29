#!/usr/bin/env python3
"""控制栏悬浮交互：和 Windows 版一致，五个按钮悬浮即开弹层。

Wine 真机（UZPlayer.exe）实测：
  倍速 / 清晰度 / 字幕 / 音轨  → 悬浮出小弹层（前两个按用户要求收窄到 240）
  音量                        → 悬浮出竖条
  设置齿轮 / 选集 / 全屏       → 悬浮不出东西，必须点
弹层底边贴控制栏顶、水平中心对准触发按钮；指针往上走进弹层不能被掐掉；
点同一个按钮不会收起（官方是关掉立刻重开）。

判据：播放器 stderr 的 `[bar] 悬浮打开弹层：` 日志 + 弹层 X 窗口的 Map State。
"""
import json
import os
import re
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "target/release/zspace-player"
MEDIA = ROOT / "selftest/media"
PORT = int(os.environ.get("HOVER_PORT", "13931"))
OUT = Path(os.environ.get("HOVER_OUT", "/tmp/hover"))
OUT.mkdir(exist_ok=True)
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin"}

PASS = FAIL = 0
WID = None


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
    d = dict(re.findall(r"^(\w+)=(-?\d+)$",
                        sh("xdotool", "getwindowgeometry", "--shell", w).stdout, re.M))
    return w, int(d["X"]), int(d["Y"]), int(d["WIDTH"]), int(d["HEIGHT"])


def window_map(w, h):
    """找指定尺寸的 override-redirect 窗口，返回 Map State。"""
    for line in sh("xwininfo", "-root", "-children").stdout.splitlines():
        m = re.search(r"(0x[0-9a-f]+)\s.*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)", line)
        if not m or int(m.group(2)) != w or int(m.group(3)) != h:
            continue
        info = sh("xwininfo", "-id", m.group(1)).stdout
        st = re.search(r"Map State:\s*(\S+)", info)
        return st.group(1) if st else "?"
    return None


def popups():
    """当前可见的弹层窗口：宽 240/320 的列表，或 56×168 的音量条。"""
    out = []
    for line in sh("xwininfo", "-root", "-children").stdout.splitlines():
        m = re.search(r"(0x[0-9a-f]+)\s.*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)", line)
        if not m:
            continue
        wid, w, h, px, py = m.group(1), int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5))
        if not (((w in (240, 320)) and 60 <= h <= 360) or (w == 56 and h == 168)):
            continue
        info = sh("xwininfo", "-id", wid).stdout
        if "IsViewable" in info:
            out.append((px, py, w, h))
    return out


def any_popup():
    ps = popups()
    p = ps[0] if ps else None
    return f"{p[2]}x{p[3]}" if p else None


def popup_geo(w):
    for p in popups():
        if p[2] == w:
            return p
    return None


def hover(x, y, wait=0.55, raise_first=True):
    # 桌面上别的窗口（聊天框等）可能盖住控制栏，导致 xdotool 的点击/移动
    # 根本没送到播放器；每次悬浮前把播放器抬回顶层。
    if raise_first and WID:
        sh("xdotool", "windowraise", WID)
    sh("xdotool", "mousemove", "--sync", str(x + 8), str(y))
    time.sleep(0.12)
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.12)
    # X 会合并连续 MotionNotify；再抖一下确保最后位置真的送到播放器，
    # 否则从弹层直接跳到别的按钮时会按旧坐标误开上一个菜单。
    sh("xdotool", "mousemove", "--sync", str(x - 1), str(y))
    time.sleep(0.05)
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(wait)


def main():
    for p in sh("pgrep", "-x", "zspace-player").stdout.split():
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
    log = open(OUT / "player.log", "w")
    player = subprocess.Popen([str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
                              stdout=subprocess.DEVNULL, stderr=log, env=ENV)
    time.sleep(5)

    wid, x, y, w, h = geo()
    WID = wid
    sh("xdotool", "windowactivate", "--sync", wid)
    sh("xdotool", "windowraise", wid)
    print(f"窗口 {x},{y} {w}x{h}")
    bar_y = y + h - 33

    # 先把鼠标放进控制栏，保证条不会自动收起
    hover(x + 36, bar_y)

    def logged(tag):
        log.flush()
        return tag in (OUT / "player.log").read_text(errors="replace")

    # 官方悬浮即开的五个按钮。我们控制栏的按钮中心见 bar.rs::draw_buttons。
    cases = [
        ("Speed", 905),
        ("Quality", 969),
        ("Subtitle", 1028),
        ("Audio", 1084),
        ("Volume", 1196),
    ]
    before = (OUT / "player.log").read_text(errors="replace").count("[bar] 悬浮打开弹层")
    for kind, cx in cases:
        hover(x + cx, bar_y)
        now = (OUT / "player.log").read_text(errors="replace")
        opened = now.count("[bar] 悬浮打开弹层") > before
        before = now.count("[bar] 悬浮打开弹层")
        p = any_popup()
        if opened and p:
            ok(f"悬浮 {kind}：弹层打开（{p}）")
        else:
            bad(f"悬浮 {kind}：opened={opened} popup={p}")

    # 弹层位置：底边贴控制栏顶、中心对准触发按钮；倍速/清晰度收窄到 240
    hover(x + 905, bar_y)
    p = popup_geo(240)
    if not p:
        bad("倍速弹层没找到 240 宽的可见窗口")
    else:
        px, py, pw, ph = p
        dc = abs(px + pw / 2 - (x + 905))
        db = abs(py + ph - (y + h - 66))
        if dc <= 3 and db <= 3:
            ok(f"倍速弹层对齐按钮（中心差 {dc}px，底边差 {db}px，{pw}x{ph}）")
        else:
            bad(f"倍速弹层错位：中心差 {dc}px，底边差 {db}px，几何 {p}")

    # 用户实测的坑：悬浮后鼠标往上移，弹层被 leave 掐掉，选不中行。
    # 分几步往上走，每一步都确认弹层还活着。
    lost = None
    for up in (6, 14, 26, 44, 70, 100, 140):
        sh("xdotool", "mousemove", "--sync", str(x + 905), str(bar_y - up))
        time.sleep(0.08)
        if not popup_geo(240):
            lost = up
            break
    if lost is None:
        ok("悬浮倍速弹层：鼠标逐步上移到弹层内全程不关")
    else:
        bad(f"鼠标上移 {lost}px 时倍速弹层被关掉")
    sh("import", "-window", "root", str(OUT / "hover-speed.png"))

    # 设置齿轮和全屏悬浮都不能开弹层
    # 先离开刚才那个弹层，避免上一步的弹层残留被误判成「More 开了弹层」
    sh("xdotool", "mousemove", "--sync", str(x + 500), str(y + 200))
    time.sleep(0.4)
    for kind, cx in [("More", 1140), ("Fullscreen", 1252)]:
        hover(x + cx, bar_y)
        now = (OUT / "player.log").read_text(errors="replace")
        opened = now.count("[bar] 悬浮打开弹层") > before
        before = now.count("[bar] 悬浮打开弹层")
        # 判据看最终可见窗口：X 合并 MotionNotify 时，上一段的旧坐标可能
        # 先送出一个 Speed 开→关的瞬态日志，但按钮本身不会留下弹层。
        if not any_popup():
            ok(f"悬浮 {kind}：不开弹层（要点）")
        else:
            bad(f"悬浮 {kind}：不该开弹层却开了（可见={popups()}）")

    # 移开触发按钮 → 悬浮弹层收起
    hover(x + 905, bar_y)
    if any_popup():
        hover(x + 500, y + 200)
        time.sleep(0.4)
        if not any_popup():
            ok("鼠标离开按钮到画面：悬浮弹层收起")
        else:
            bad(f"鼠标离开后弹层还在：{any_popup()}")
    else:
        bad("准备收起测试时弹层没开")

    # 悬浮开的弹层，鼠标往里走不能收掉，否则条目根本选不中
    sh("xdotool", "windowactivate", "--sync", wid)
    sh("xdotool", "windowraise", wid)
    hover(x + 905, bar_y)
    sh("xdotool", "mousemove", "--sync", str(x + 905), str(y + h - 66 - 146))
    time.sleep(0.5)
    if any_popup():
        ok("悬浮弹层：鼠标移进弹层不会收起")
    else:
        bad("鼠标移进悬浮弹层后弹层被收起，条目选不中")

    # 点击设置齿轮：必须打开；再点一次不能收起（官方行为）
    # 桌面上别的窗口可能刚好浮起来，所以每次点击前都把播放器抬回顶层
    sh("xdotool", "windowactivate", "--sync", wid)
    sh("xdotool", "windowraise", wid)
    time.sleep(0.3)
    sh("xdotool", "mousemove", "--sync", str(x + 1140), str(bar_y))
    time.sleep(0.2)
    sh("xdotool", "click", "1")
    time.sleep(0.6)
    st = window_map(720, 490)
    if st == "IsViewable":
        ok("点击齿轮：设置面板打开")
    else:
        bad(f"点击齿轮没开设置面板（{st}）")
    sh("xdotool", "windowactivate", "--sync", wid)
    sh("xdotool", "windowraise", wid)
    sh("xdotool", "mousemove", "--sync", str(x + 1140), str(bar_y))
    time.sleep(0.2)
    sh("xdotool", "click", "1")
    time.sleep(0.6)
    st = window_map(720, 490)
    if st == "IsViewable":
        ok("再点齿轮：设置面板保持打开（官方不收起）")
    else:
        bad(f"再点齿轮把设置面板收起了（{st}）")

    def settings_visible():
        return window_map(720, 490) == "IsViewable"

    # 点击打开的面板不属于悬浮菜单：离开齿轮和控制栏都不能关闭。
    sh("xdotool", "mousemove", "--sync", str(x + 500), str(y + 50))
    time.sleep(0.5)
    if settings_visible():
        ok("点击设置后移出齿轮和控制栏：面板保持打开")
    else:
        bad("点击设置后鼠标移出控制栏，面板被关闭")

    # 经过悬浮按钮也不能把设置面板替换成倍速菜单。
    hover(x + 905, bar_y)
    if settings_visible() and not popup_geo(240):
        ok("点击设置后经过倍速按钮：仍是设置面板")
    else:
        bad(f"经过倍速按钮后面板被替换或关闭：settings={settings_visible()} popup={popups()}")

    panel_x = x + (w - 720) // 2
    panel_y = y + (h - 490) // 2
    sh("xdotool", "mousemove", "--sync", str(panel_x + 360), str(panel_y + 245))
    time.sleep(0.5)
    if settings_visible():
        ok("点击设置后鼠标进入面板：面板保持打开且可操作")
    else:
        bad("鼠标进入设置面板后面板被关闭")

    sh("xdotool", "mousemove", "--sync", str(panel_x + 690), str(panel_y + 30))
    time.sleep(0.15)
    sh("xdotool", "click", "1")
    time.sleep(0.5)
    if not settings_visible():
        ok("设置面板关闭叉：仍可正常关闭")
    else:
        bad("设置面板关闭叉无法关闭")

    sh("import", "-window", "root", str(OUT / "final.png"))
    player.terminate()
    mock.terminate()
    print(f"\n证据：{OUT}")
    print(f"{PASS} 通过 / {FAIL} 失败")
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
