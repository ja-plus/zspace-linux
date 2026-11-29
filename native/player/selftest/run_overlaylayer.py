#!/usr/bin/env python3
"""片头提示卡片不能盖到别的应用头上。

判据直接查「跳过片头」那个 136x34 的 override-redirect X 窗口的 Map State：
  - 播放器是当前窗口 → IsViewable
  - 切到别的应用      → IsUnMapped（和控制栏/弹层一样主动收起）
  - 切回播放器        → 重新出现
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
PORT = 13923
OUT = Path("/tmp/overlaylayer")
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


def skip_state():
    """找 136x34 的小提示窗口，返回 Map State。"""
    for line in sh("xwininfo", "-root", "-children").stdout.splitlines():
        m = re.search(r"(0x[0-9a-f]+)\s.*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)", line)
        if not m or (int(m.group(2)), int(m.group(3))) != (136, 34):
            continue
        info = sh("xwininfo", "-id", m.group(1)).stdout
        st = re.search(r"Map State:\s*(\S+)", info)
        return m.group(1), st.group(1) if st else "?"
    return None, None


def main():
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
         "--media", "multitrack.mkv", "--port", str(PORT), "--close-after", "90",
         "--skip-start", "50", "--log", str(OUT / "mock.jsonl")],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    try:
        time.sleep(1.4)
        enc = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                            separators=(",", ":")))
        player = subprocess.Popen(
            [str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
            stdout=subprocess.DEVNULL, stderr=open(OUT / "player.log", "w"), env=ENV)
        try:
            time.sleep(5)
            wid, x, y, w, h = geo()
            sh("xdotool", "windowactivate", "--sync", wid)
            # 片头提示按秒数刷新文案，窗口一直映射；等它出现
            sid = st = None
            for _ in range(20):
                sid, st = skip_state()
                if st == "IsViewable":
                    break
                time.sleep(0.3)
            if st == "IsViewable":
                ok(f"播放器聚焦时片头提示显示（{sid}）")
            else:
                bad(f"片头提示没出现（{st}）")
                return 1

            xt = subprocess.Popen(
                ["xterm", "-bg", "white", "-fg", "black", "-geometry", "100x20+0+0", "-e", "sleep", "60"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=ENV)
            try:
                time.sleep(1.2)
                xid = sh("xdotool", "search", "--class", "XTerm").stdout.split()[0]
                sh("xdotool", "windowmove", "--sync", xid, str(x + w // 2), str(y + h - 200))
                sh("xdotool", "windowsize", "--sync", xid, str(w // 2), "220")
                sh("xdotool", "windowmove", "--sync", xid, str(x + w // 2), str(y + h - 200))
                sh("xdotool", "windowactivate", "--sync", xid)
                sh("xdotool", "windowraise", xid)
                time.sleep(1.2)
                _, st = skip_state()
                if st == "IsUnMapped":
                    ok("切到别的应用后片头提示收起")
                else:
                    bad(f"切到别的应用后片头提示仍映射（{st}）")
                sh("import", "-window", "root", str(OUT / "covered.png"))
                sx, sy = x + w - 92, y + h - 101  # 提示卡片中心（右下角）
                val = int(float(sh("convert", str(OUT / "covered.png"),
                                   "-crop", f"12x12+{sx - 6}+{sy - 6}", "+repage",
                                   "-format", "%[fx:int(mean.r*255)]", "info:").stdout or 0))
                print(f"提示原位置采样 ({sx},{sy}) 亮度 {val}")
                if val > 200:
                    ok(f"别的应用白底完整露出，提示没有翻到它上面（{val}）")
                else:
                    bad(f"提示区域仍被盖住（亮度 {val}，应为白底）")
            finally:
                xt.terminate()
                try:
                    xt.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    xt.kill()

            time.sleep(0.8)
            sh("xdotool", "windowactivate", "--sync", wid)
            time.sleep(0.8)
            _, st = skip_state()
            if st == "IsViewable":
                ok("切回播放器后片头提示恢复")
            else:
                bad(f"切回播放器后片头提示没回来（{st}）")
            sh("import", "-window", "root", str(OUT / "final.png"))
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

    print(f"\n证据：{OUT}")
    print(f"{PASS} 通过 / {FAIL} 失败")
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
