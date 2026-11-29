#!/usr/bin/env python3
"""HDR 色调映射自测：确认引擎真的在做 HDR→SDR，而不是把 PQ 码值直接当 SDR 播。

样片 `selftest/media/hdr10.mkv` 是 8 个 PQ 编码色块（10bit HEVC，bt2020/smpte2084）：

    上排：0nit / 1nit / 18nit / 100nit 白
    下排：100nit 红 / 100nit 绿 / 100nit 蓝 / 1000nit 白

判据是绝对亮度，而不是「两种模式有差异」：

* 没做色调映射（VLC 3）：1000nit 白 → **191** 左右，PQ 0.5 的 100nit 白 → 128，
  红只有 129（颜色寡淡）。
* 做了色调映射（VLC 4 + libplacebo，spline 到屏幕峰值 203nits）：
  1000nit 白 → **201**，红 → 159。

样片不在仓库里（`selftest/media/` 已 gitignore），生成方法见文件末尾。

用法：
    ZSPACE_VLC4_DIR=$PWD/../work/vlc4 python3 selftest/measure_hdr_colors.py
"""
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
SAMPLE = MEDIA / "hdr10.mkv"
OUT = Path("/tmp/hdrcolors")
OUT.mkdir(exist_ok=True)
PORT = 13971
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin:/usr/local/bin"}
# 让被测进程用同一套 VLC 运行时（不设就回落系统 VLC 3，那样测的是旧行为）
if os.environ.get("ZSPACE_VLC4_DIR"):
    ENV["ZSPACE_VLC4_DIR"] = os.environ["ZSPACE_VLC4_DIR"]

BLOCKS = ["0nit", "1nit", "18nit", "100nit白",
          "红", "绿", "蓝", "1000nit白"]

# 1000nit 白在 SDR 屏上的目标亮度：没映射最多 191，映射后 ≥195
PEAK_MIN = 195


def sh(*cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, env=ENV, **kw)


def geom():
    wid = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()[0]
    out = sh("xdotool", "getwindowgeometry", "--shell", wid).stdout
    d = dict(re.findall(r"^(\w+)=(-?\d+)$", out, re.M))
    return int(d["X"]), int(d["Y"]), int(d["WIDTH"]), int(d["HEIGHT"])


def shot(name):
    p = OUT / f"{name}.png"
    sh("import", "-window", "root", str(p))
    return p


def pixel(png, x, y, size=8):
    txt = sh("convert", str(png), "-crop", f"{size}x{size}+{x}+{y}", "+repage",
             "-format",
             "%[fx:int(mean.r*255)] %[fx:int(mean.g*255)] %[fx:int(mean.b*255)]",
             "info:").stdout.split()
    return tuple(int(v) for v in txt)


def probe(png):
    x, y, w, h = geom()
    out = []
    for r in range(2):
        for c in range(4):
            cx = int(x + w * (c + 0.5) / 4)
            cy = int(y + h * (r + 0.5) / 2)
            out.append(pixel(png, cx, cy))
    return out


def click(x, y, wait=0.6):
    sh("xdotool", "mousemove", str(x), str(y))
    time.sleep(0.12)
    sh("xdotool", "click", "1")
    time.sleep(wait)


def main():
    if not SAMPLE.exists():
        print(f"缺少样片：{SAMPLE}\n生成方法见本文件末尾注释", file=sys.stderr)
        return 2
    for p in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", p)
    time.sleep(0.3)
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
         "--media", SAMPLE.name, "--port", str(PORT), "--close-after", "120",
         "--log", str(OUT / "mock.jsonl")],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    time.sleep(1.4)
    enc = urllib.parse.quote('{"server":{"ip":"127.0.0.1","port":%d}}' % PORT)
    player = subprocess.Popen([str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
                              stdout=subprocess.DEVNULL,
                              stderr=open(OUT / "player.log", "w"), env=ENV)
    time.sleep(9.0)

    pa = probe(shot("compat"))

    x, y, w, h = geom()
    px, py = x + (w - 720) // 2, y + (h - 490) // 2
    click(x + w - 140, y + h - 31, 0.8)      # 齿轮
    click(px + 80, py + 140, 0.6)            # 左栏 HDR/杜比
    click(px + 400, py + 300, 3.0)           # 杜比模式（会重开媒体）
    click(x + w - 140, y + h - 31, 1.0)      # 关面板
    time.sleep(1.5)

    pb = probe(shot("dolby"))

    print(f"{'色块':10} {'兼容模式':>16} {'杜比模式':>16}")
    for i, name in enumerate(BLOCKS):
        print(f"{name:10} {str(pa[i]):>16} {str(pb[i]):>16}")

    peak = max(min(pa[7][0], pa[7][1], pa[7][2]), min(pb[7][0], pb[7][1], pb[7][2]))
    red = max(pa[4][0], pb[4][0])
    player.terminate()
    mock.terminate()

    print(f"\n1000nit 白峰值：{peak}（阈值 ≥{PEAK_MIN}）")
    print(f"红色通道：{red}（未映射时约 129）")
    if peak >= PEAK_MIN:
        print("结论：引擎做了 HDR→SDR 色调映射，PASS")
        return 0
    print("结论：没有色调映射（PQ 码值被直接当 SDR 播），FAIL")
    return 1


if __name__ == "__main__":
    sys.exit(main())

# 生成样片（PQ 编码的 8 色块，8 秒）：
#   python3 - <<'PY'
#   W,H=640,360
#   def pq(L):
#       Y=max(L,0.0)/10000.0; m1,m2=0.1593017578125,78.84375
#       c1,c2,c3=0.8359375,18.8515625,18.6875; p=Y**m1
#       return ((c1+c2*p)/(1+c3*p))**m2
#   blocks=[((0,0,0),0.0),((1,1,1),1.0),((1,1,1),18.0),((1,1,1),100.0),
#           ((1,0,0),100.0),((0,1,0),100.0),((0,0,1),100.0),((1,1,1),1000.0)]
#   bw,bh=W//4,H//2; px=bytearray()
#   for y in range(H):
#       for x in range(W):
#           rgb,nit=blocks[min((y//bh)*4+(x//bw),7)]
#           for v in rgb:
#               px+=int(round(pq(nit*v)*65535)).to_bytes(2,'big')
#   open('frame.ppm','wb').write(b'P6\n%d %d\n65535\n'%(W,H)+bytes(px))
#   PY
#   ffmpeg -y -loop 1 -framerate 25 -i frame.ppm -t 8 \
#     -vf "scale=in_range=full:out_range=tv:in_color_matrix=bt2020nc:out_color_matrix=bt2020nc,format=yuv420p10le" \
#     -c:v libx265 -preset ultrafast -x265-params \
#     "hdr-opt=1:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc" \
#     -pix_fmt yuv420p10le selftest/media/hdr10.mkv
