#!/usr/bin/env python3
"""首次打开时「正在加载…」卡片必须真的画出内容，不能只剩一块灰底。

根因回归：overlay.rs 的小卡片曾被「先 put_image 再 map_window」。
X11 不保留未映射窗口的内容，映射后露出 background_pixel #101010，
表现就是截图里中间一块纯灰、没有圆弧也没有文字。big 窗口一直是先 map 再画。

判据：等 152x44 的加载卡片一映射就抓它自己的像素，要求
  - 颜色数明显 > 1（纯色块只有一种颜色）
  - 有 accent 蓝像素（转圈弧线）
  - 有浅色像素（「正在加载…」）
  - #101010 窗口底色占比 < 50%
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
PORT = 13927
OUT = Path("/tmp/loadingcard")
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


def card_window():
    """找 152x44 的加载卡片窗口（跳过提示是 136x34，不会混）。"""
    for line in sh("xwininfo", "-root", "-children").stdout.splitlines():
        m = re.search(r"(0x[0-9a-f]+)\s.*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)", line)
        if not m or (int(m.group(2)), int(m.group(3))) != (152, 44):
            continue
        return m.group(1)
    return None


def map_state(win):
    info = sh("xwininfo", "-id", win).stdout
    m = re.search(r"Map State:\s*(\S+)", info)
    return m.group(1) if m else "?"


def main():
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"),
         "--media-dir", str(MEDIA), "--media", "multitrack.mkv",
         "--port", str(PORT), "--close-after", "40",
         "--log", str(OUT / "mock.jsonl")],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    try:
        time.sleep(1.4)
        enc = urllib.parse.quote(json.dumps(
            {"server": {"ip": "127.0.0.1", "port": PORT}},
            separators=(",", ":")))
        player = subprocess.Popen(
            [str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
            stdout=subprocess.DEVNULL, stderr=open(OUT / "player.log", "w"), env=ENV)
        try:
            # 加载卡片只亮约 1s，而且 modes_for 要求播放器是活动窗口才显示。
            # 从启动那一刻就轮询 + 反复 activate，不能先 sleep 2s（会错过）。
            win = None
            for _ in range(250):
                ids = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()
                if ids:
                    sh("xdotool", "windowactivate", "--sync", ids[0])
                win = card_window()
                if win and map_state(win) == "IsViewable":
                    break
                time.sleep(0.02)
            if not win or map_state(win) != "IsViewable":
                bad("首次加载卡片没有出现")
                return 1
            ok(f"首次加载卡片已映射（{win}）")

            shot = OUT / "card.png"
            sh("import", "-window", win, str(shot))
            if not shot.exists():
                bad("抓取加载卡片截图失败")
                return 1

            raw = subprocess.run(
                ["convert", str(shot), "-depth", "8", "rgb:-"],
                capture_output=True, env=ENV).stdout
            px = [(raw[i], raw[i + 1], raw[i + 2]) for i in range(0, len(raw), 3)]
            colors = set(px)
            gray = sum(1 for r, g, b in px if (r, g, b) == (16, 16, 16))
            blue = sum(1 for r, g, b in px if b > r + 30 and b > g + 20)
            light = sum(1 for r, g, b in px if r > 150 and g > 150)
            print(f"卡片 {len(px)}px / {len(colors)} 色 / #101010={gray} "
                  f"/ 蓝={blue} / 亮={light}  → {shot}")

            if gray * 2 < len(px):
                ok(f"卡片不是纯窗口底色（#101010 占 {gray}/{len(px)}）")
            else:
                bad(f"卡片仍是纯灰块（#101010 占 {gray}/{len(px)}）—— X11 丢了未映射窗口内容")
            if len(colors) > 20:
                ok(f"卡片有实际绘制内容（{len(colors)} 色）")
            else:
                bad(f"卡片颜色过少（{len(colors)} 色）")
            if blue > 15:
                ok(f"转圈弧线可见（蓝像素 {blue}）")
            else:
                bad(f"转圈弧线缺失（蓝像素 {blue}）")
            if light > 15:
                ok(f"「正在加载…」文字可见（亮像素 {light}）")
            else:
                bad(f"「正在加载…」文字缺失（亮像素 {light}）")
        finally:
            player.terminate()
            try:
                player.wait(timeout=5)
            except subprocess.TimeoutExpired:
                player.kill()
    finally:
        mock.terminate()
        try:
            mock.wait(timeout=5)
        except subprocess.TimeoutExpired:
            mock.kill()

    print(f"\n结果：{PASS} passed / {FAIL} failed")
    return 1 if FAIL else 0


if __name__ == "__main__":
    sys.exit(main())
