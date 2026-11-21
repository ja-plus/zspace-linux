#!/usr/bin/env python3
"""同帧比较 兼容模式 / 杜比模式(=vout=gl) 的视频区颜色。

用静态色块样片，所以两次截图内容完全一致，像素差异只可能来自视频输出管线。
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
PORT = 13895
OUT = Path("/tmp/voutcheck")
OUT.mkdir(exist_ok=True)
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin:/usr/local/bin"}

def sh(*cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, env=ENV, **kw)

def geom():
    wid = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()[0]
    out = sh("xdotool", "getwindowgeometry", "--shell", wid).stdout
    d = dict(re.findall(r"^(\w+)=(-?\d+)$", out, re.M))
    return wid, int(d["X"]), int(d["Y"]), int(d["WIDTH"]), int(d["HEIGHT"])

def shot(name):
    p = OUT / f"{name}.png"
    sh("import", "-window", "root", str(p))
    return p

def pixel(png, x, y, size=10):
    """返回 (r,g,b) 0-255。"""
    txt = sh("convert", str(png), "-crop", f"{size}x{size}+{x}+{y}", "+repage",
             "-format", "%[fx:int(mean.r*255)] %[fx:int(mean.g*255)] %[fx:int(mean.b*255)]",
             "info:").stdout.split()
    return tuple(int(v) for v in txt)

PATCHES = [("红", .10, .22), ("绿", .34, .22), ("蓝", .59, .22),
           ("黄", .84, .22), ("灰", .22, .72), ("白", .72, .72)]

def probe(png, x, y, w, h):
    out = {}
    for name, fx, fy in PATCHES:
        out[name] = pixel(png, int(x + w * fx), int(y + h * fy))
    return out

def click(x, y, wait=0.6):
    sh("xdotool", "mousemove", str(x), str(y))
    time.sleep(0.12)
    sh("xdotool", "click", "1")
    time.sleep(wait)

def ensure_sample():
    """六色静态色块：颜色固定，两次截图的差异只可能来自视频输出管线。"""
    png = MEDIA / "patches.png"
    mkv = MEDIA / "patches.mkv"
    if mkv.exists():
        return
    MEDIA.mkdir(parents=True, exist_ok=True)
    subprocess.run(["convert", "-size", "640x360", "xc:black",
                    "-fill", "#C02020", "-draw", "rectangle 0,0 160,180",
                    "-fill", "#20C020", "-draw", "rectangle 160,0 320,180",
                    "-fill", "#2020C0", "-draw", "rectangle 320,0 480,180",
                    "-fill", "#C0C020", "-draw", "rectangle 480,0 640,180",
                    "-fill", "#808080", "-draw", "rectangle 0,180 320,360",
                    "-fill", "#FFFFFF", "-draw", "rectangle 320,180 640,360",
                    str(png)], env=ENV, check=True)
    subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-y",
                    "-loop", "1", "-i", str(png), "-t", "20", "-r", "25",
                    "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                    str(mkv)], env=ENV, check=True)


def main():
    ensure_sample()
    for p in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", p)
    time.sleep(0.3)
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
         "--media", "patches.mkv", "--port", str(PORT), "--close-after", "90",
         "--log", str(OUT / "mock.jsonl")],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    time.sleep(1.4)
    enc = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                        separators=(",", ":")))
    player = subprocess.Popen([str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
                              stdout=subprocess.DEVNULL,
                              stderr=open(OUT / "player.log", "w"), env=ENV)
    time.sleep(4.5)

    _, x, y, w, h = geom()
    a = shot("compat")
    pa = probe(a, x, y, w, h)

    wid, x, y, w, h = geom()
    px, py = x + (w - 720) // 2, y + (h - 490) // 2
    click(x + w - 140, y + h - 31, 0.8)      # 齿轮
    click(px + 80, py + 140, 0.6)            # 左栏 HDR/杜比
    click(px + 400, py + 300, 3.0)           # 杜比模式（会重开媒体）
    click(x + w - 140, y + h - 31, 1.0)      # 关面板

    wid, x, y, w, h = geom()
    b = shot("gl")
    pb = probe(b, x, y, w, h)

    print(f"{'块':4} {'兼容模式':>16} {'杜比模式(gl)':>16}   差值")
    worst = 0
    for name, _, _ in PATCHES:
        d = max(abs(pb[name][i] - pa[name][i]) for i in range(3))
        worst = max(worst, d)
        print(f"{name:4} {str(pa[name]):>16} {str(pb[name]):>16}   {d}")
    print(f"\n最大通道差：{worst}/255")
    print("结论：" + ("两种输出颜色一致（差值 ≤3 视为同一颜色，压缩误差）"
                    if worst <= 3 else f"**颜色被改变了 {worst}**，需要处理"))

    player.terminate()
    mock.terminate()
    return 0 if worst <= 3 else 1

if __name__ == "__main__":
    sys.exit(main())
