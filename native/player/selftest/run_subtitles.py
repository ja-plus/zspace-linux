#!/usr/bin/env python3
"""字幕弹层：条目多时能不能滚、名字是不是语言名、选中能不能真生效。

一张 45 秒样片配 14 条不同语言的字幕（假主进程 --sub-count），检查四件事：
  1. 标签是「外挂字幕 / 英文 / 日语 / …」而不是「字幕 1、字幕 2」；
  2. 条目超出 360 高的弹层时右侧出现滚动条；
  3. 滚轮能滚，滚到底能点到最后一个（行号 → NAS index 换算正确）；
  4. 选中态按条目的 index 比对（以前拿列表位置比 NAS index，radio 永远不亮）。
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
PORT = 13897
OUT = Path("/tmp/subcheck")
OUT.mkdir(exist_ok=True)
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin:/usr/local/bin"}

PASS = FAIL = 0


def ok(msg):
    global PASS
    PASS += 1
    print(f"[PASS] {msg}")


def bad(msg):
    global FAIL
    FAIL += 1
    print(f"[FAIL] {msg}")


def sh(*cmd):
    return subprocess.run(cmd, capture_output=True, text=True, env=ENV)


def geometry():
    wid = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()[0]
    out = sh("xdotool", "getwindowgeometry", "--shell", wid).stdout
    d = dict(re.findall(r"^(\w+)=(-?\d+)$", out, re.M))
    return wid, int(d["X"]), int(d["Y"]), int(d["WIDTH"]), int(d["HEIGHT"])


def click(x, y, wait=0.6):
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.2)
    sh("xdotool", "click", "1")
    time.sleep(wait)


def wheel(x, y, down=True, times=1):
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.15)
    btn = "5" if down else "4"
    for _ in range(times):
        sh("xdotool", "click", btn)
        time.sleep(0.08)
    time.sleep(0.4)


def popup_rect(size=(320, 360)):
    """弹层是 override-redirect 窗口，直接从 X 树里按尺寸找，别自己算居中公式
    （第一版就是算错了 92px，截图截到视频上去了）。"""
    out = sh("xwininfo", "-root", "-children").stdout
    for line in out.splitlines():
        m = re.search(r"\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)\s+\+", line)
        if m and int(m.group(1)) == size[0] and int(m.group(2)) == size[1]:
            return int(m.group(3)), int(m.group(4))
    return None


def mean_col(png, x, y, w, h):
    """一列像素的平均亮度，用来判断滚动条在不在。"""
    txt = sh("convert", str(png), "-crop", f"{w}x{h}+{x}+{y}", "+repage",
             "-colorspace", "Gray", "-format", "%[fx:mean]", "info:").stdout.strip()
    return float(txt or 0)


def main():
    for p in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", p)
    time.sleep(0.3)
    log_path = OUT / "player.log"
    ack_mode = os.environ.get("SUB_ACK_MODE", "index")
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
         "--media", "multitrack.mkv", "--sub-count", "14", "--port", str(PORT),
         "--close-after", "120", "--log", str(OUT / "mock.jsonl"),
         "--subtitle-ack-mode", ack_mode],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    time.sleep(1.4)
    enc = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                        separators=(",", ":")))
    player = subprocess.Popen([str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
                              stdout=subprocess.DEVNULL, stderr=open(log_path, "w"), env=ENV)
    time.sleep(4.5)

    # 字幕按钮在右簇：全屏(w-56) 音量(w-112) 齿轮(w-168) 音轨(w-224) 字幕(w-280)
    rect = None
    for attempt in range(4):
        wid, x, y, w, h = geometry()           # 每次点之前重读：WM 会挪窗口
        # 控制栏只在播放器是活动窗口时显示：先激活再点
        sh("xdotool", "windowactivate", "--sync", wid)
        print(f"窗口 {x},{y} {w}x{h}（第 {attempt + 1} 次点击）")
        click(x + w - 252, y + h - 31, 0.8)
        for _ in range(10):
            rect = popup_rect()
            if rect:
                break
            time.sleep(0.15)
        if rect:
            break
    time.sleep(0.4)
    sh("import", "-window", "root", str(OUT / "popup-open.png"))
    if rect is None:
        print("FAIL: 找不到 320x360 的弹层窗口")
        player.terminate()
        mock.terminate()
        return 1
    popup_x, popup_y = rect
    print(f"弹层位置 {popup_x},{popup_y}")
    sh("convert", str(OUT / "popup-open.png"), "-crop", f"320x360+{popup_x}+{popup_y}",
       "+repage", str(OUT / "popup-open-crop.png"))
    log = log_path.read_text(errors="replace")

    m = re.search(r"\[bar\] 字幕弹层 (\d+) 项：\[(.*?)\]", log)
    if m:
        n = int(m.group(1))
        labels = [s.strip().strip('"') for s in m.group(2).split(", ")]
        print(f"弹层 {n} 项：{labels}")
        if n == 17:
            ok("弹层列出 14 条外挂字幕、2 条内嵌字幕和「不显示字幕」")
        else:
            bad(f"弹层条数不对：{n}")
        if "外挂字幕" in labels and "英文" in labels and "日语" in labels and "中文" in labels:
            ok("标签是语言名（外挂字幕 / 英文 / 日语 / 中文）")
        else:
            bad(f"标签没换成语言名：{labels}")
        if any(re.fullmatch(r"字幕 \d+", s) for s in labels):
            bad("仍有「字幕 N」这种没名字的条目")
        else:
            ok("没有「字幕 N」兜底名")
        if labels[1] == "外挂字幕":
            ok("tags.title 优先于语言名")
        else:
            bad(f"title 没有优先：{labels[1]}")
    else:
        bad("日志里没有字幕弹层标签（没打开？）")

    # 滚动条：右侧 3px 那一条应比左边紧邻的一列更亮
    bar_col = mean_col(OUT / "popup-open.png", popup_x + 314, popup_y + 70, 3, 270)
    ref_col = mean_col(OUT / "popup-open.png", popup_x + 306, popup_y + 70, 3, 270)
    print(f"滚动条列亮度 {bar_col:.4f} vs 参考列 {ref_col:.4f}")
    if bar_col > ref_col + 0.01:
        ok("条目超出时出现了滚动条")
    else:
        bad("没看到滚动条")

    # 滚轮：滚到底（10 格 × 60px 足够超过 scroll_max）
    rect2 = popup_rect()
    print(f"滚动前弹层位置 {rect2}（打开时 {popup_x},{popup_y}）")
    if rect2:
        popup_x, popup_y = rect2
    wheel(popup_x + 160, popup_y + 200, down=True, times=10)
    sh("import", "-window", "root", str(OUT / "popup-scrolled.png"))
    sh("convert", str(OUT / "popup-scrolled.png"), "-crop", f"320x360+{popup_x}+{popup_y}",
       "+repage", str(OUT / "popup-scrolled-crop.png"))

    # 滚到底后点第 14 条外挂字幕：NAS index 18。
    # 17 行滚到底时该行位于弹层局部 y≈237，最后两行才是引擎发现的内嵌轨道。
    rect3 = popup_rect()
    if rect3:
        if rect3 != (popup_x, popup_y):
            print(f"点击前弹层又挪到 {rect3}")
        popup_x, popup_y = rect3
    print(f"点第 14 条外挂字幕：({popup_x + 160},{popup_y + 237})，弹层 {popup_x},{popup_y}")
    click(popup_x + 160, popup_y + 237, 9.0 if ack_mode == "drop" else 1.2)
    log = log_path.read_text(errors="replace")
    if "选择字幕 行=14 → NAS index=18" in log:
        ok("点最后一行换算成 NAS index 18")
    else:
        lines = [l for l in log.splitlines() if "选择字幕" in l][-3:]
        bad(f"行号→index 换算不对：{lines}")
    if "subtitle_index=18" in log:
        ok("上行 11/2 带的是 NAS index（不再是行号）")
    else:
        bad("上行 11/2 没带 NAS index")
    # 回包要真的把外挂字幕加载起来：以前 11/3 把它当 VLC 轨道序号，
    # index=18 直接"越界"，等于没切
    if "已加载外挂字幕 index=18" in log:
        ok("11/3 回包后真的加载了 index=18 的外挂字幕")
    else:
        bad("回包后没有加载外挂字幕（选了等于没反应）")
    if ack_mode == "uri":
        if "TRANSCODE-SUB" in log and "已加载外挂字幕 index=18" in log:
            ok("11/3 带新地址时保留 NAS 列表并重新加载 index=18")
        else:
            bad("11/3 带新地址时丢失了 NAS 字幕状态")
    elif ack_mode == "drop":
        if "等待 11/3 超时，回退本地切字幕" in log and "已加载外挂字幕 index=18" in log:
            ok("11/3 超时后按 NAS index=18 本地回退")
        else:
            bad("11/3 超时回退仍把 NAS index 当轨道序号")

    print(f"\n证据：{OUT}")
    print(f"{PASS} 通过 / {FAIL} 失败")
    player.terminate()
    mock.terminate()
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
