#!/usr/bin/env python3
"""字幕弹层头部三个按钮的端到端自测。

对着 Windows 版实测基线（docs/WINDOWS-UI-MEASURED.md）：
  * 搜索 → 在线字幕搜索弹层，9/1 → 9/2 → 9/3 全链路；
  * + 添加 → 本地 / NAS / 在线搜索三个入口，分别发 10/1 / 10/2 / 打开搜索；
  * 调整 → 延迟 / 字号 / 位置 / 颜色，数值写进 4/3 的 subtitle_setting。

证据落在 /tmp/subactions/。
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
PORT = 13898
OUT = Path("/tmp/subactions")
OUT.mkdir(exist_ok=True)
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin:/usr/local/bin"}

PASS = FAIL = 0
PLAYER_PID = None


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
    ids = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()
    wid = ids[0]
    out = sh("xdotool", "getwindowgeometry", "--shell", wid).stdout
    d = dict(re.findall(r"^(\w+)=(-?\d+)$", out, re.M))
    return wid, int(d["X"]), int(d["Y"]), int(d["WIDTH"]), int(d["HEIGHT"])


def popup_rect():
    """按「320 宽 + 底边贴控制栏」找我们自己的弹层，别抓到别的会话的窗口。"""
    try:
        _, px, py, pw, ph = geometry()
    except IndexError:
        return None
    bar_top = py + ph - 66
    out = sh("xwininfo", "-root", "-children").stdout
    found = []
    for line in out.splitlines():
        m = re.search(r"\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)\s+\+", line)
        if not m:
            continue
        w, h, x, y = int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4))
        if w == 320 and 120 <= h <= 360 and y + h == bar_top:
            if px - 320 <= x <= px + pw:
                found.append((x, y, h))
    return found[0] if found else None


def wait_popup(timeout=3.0):
    end = time.time() + timeout
    while time.time() < end:
        r = popup_rect()
        if r:
            return r
        time.sleep(0.15)
    return None


def click(x, y, wait=0.5):
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.12)
    sh("xdotool", "click", "1")
    time.sleep(wait)


def screenshot(name, rect):
    png = OUT / f"{name}.png"
    sh("import", "-window", "root", str(png))
    if rect:
        h = rect[2] if len(rect) > 2 else 360
        sh("convert", str(png), "-crop", f"320x{h}+{rect[0]}+{rect[1]}", "+repage",
           str(OUT / f"{name}-crop.png"))


def open_subtitle_popup():
    # 当前实现是「悬浮即开」：先离开控制栏再回来，必要时再点一次补全。
    for attempt in range(4):
        wid, x, y, w, h = geometry()
        sh("xdotool", "windowactivate", "--sync", wid)
        sh("xdotool", "mousemove", "--sync", str(x + w // 2), str(y + h // 2))
        time.sleep(0.2)
        sh("xdotool", "mousemove", "--sync", str(x + w - 252), str(y + h - 31))
        time.sleep(0.35)
        r = popup_rect()
        if r and r[2] < 220:  # 当前字幕列表 210；添加菜单 222，搜索/调整 360
            return r
        click(x + w - 252, y + h - 31, 0.5)
        r = popup_rect()
        if r and r[2] < 220:
            return r
    return None


def player_log():
    return (OUT / "player.log").read_text(errors="replace")


def mock_log():
    return (OUT / "mock.jsonl").read_text(errors="replace")


def ups():
    return [json.loads(l)["msg"] for l in mock_log().splitlines()
            if json.loads(l).get("dir") == "player->main"]


def prepare_media():
    """45s 样片不够跑完整流程，自己造一份 10 倍长的，不动 selftest/media。"""
    d = OUT / "media"
    d.mkdir(exist_ok=True)
    for name in ["sub-chi.srt", "sub-local.srt", "sub-search.srt"]:
        src = MEDIA / name
        if src.exists():
            (d / name).write_bytes(src.read_bytes())
    long = d / "long.mkv"
    if not long.exists() or long.stat().st_size < 1_000_000:
        subprocess.run(
            ["ffmpeg", "-y", "-v", "error", "-stream_loop", "9",
             "-i", str(MEDIA / "multitrack.mkv"), "-c", "copy", str(long)],
            check=True,
        )
    return d


def main():
    global PLAYER_PID
    for p in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", p)
    time.sleep(0.3)
    media_dir = prepare_media()

    log_path = OUT / "player.log"
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"),
         "--media-dir", str(media_dir), "--media", "long.mkv",
         "--port", str(PORT), "--close-after", "120",
         "--log", str(OUT / "mock.jsonl")],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    time.sleep(1.4)
    enc = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                        separators=(",", ":")))
    player = subprocess.Popen(
        [str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
        stdout=subprocess.DEVNULL, stderr=open(log_path, "w"), env=ENV)
    PLAYER_PID = player.pid
    time.sleep(4.5)

    r = open_subtitle_popup()
    if not r:
        bad("找不到字幕弹层")
        player.terminate(); mock.terminate()
        return 1
    screenshot("01-subtitle-list", r)
    ok(f"字幕弹层打开于 {r}")

    # ---- + 添加：本地 / NAS / 在线 ----
    click(r[0] + 163, r[1] + 28, 0.5)
    ar = wait_popup()
    screenshot("02-add-menu", ar)
    if "[bar] 添加字幕菜单打开" in player_log():
        ok("「+ 添加」打开了三个入口")
    else:
        bad("「+ 添加」没反应")

    # 窗口尺寸会变（164 → 222 → 360），每次都重新读，别用旧坐标
    ar = ar or r
    click(ar[0] + 100, ar[1] + 66, 0.8)
    if any(m.get("f_type") == 10 and m.get("s_type") == 1 for m in ups()):
        ok("「电脑字幕文件」发出 10/1")
    else:
        bad("本地字幕没发 10/1")

    r = open_subtitle_popup()
    click(r[0] + 163, r[1] + 28, 0.4)
    ar = wait_popup() or r
    click(ar[0] + 120, ar[1] + 106, 0.3)
    sh("xdotool", "type", "--delay", "25", "/video/test.chs.srt")
    sh("xdotool", "key", "Return")
    time.sleep(0.8)
    nas = [m for m in ups() if m.get("f_type") == 10 and m.get("s_type") == 2]
    if nas and nas[-1].get("file_path") == "/video/test.chs.srt":
        ok("「NAS 字幕文件」发出 10/2 且路径正确")
    else:
        bad(f"NAS 字幕 10/2 不对：{nas}")

    r = open_subtitle_popup()
    click(r[0] + 163, r[1] + 28, 0.4)
    ar = wait_popup() or r
    click(ar[0] + 100, ar[1] + 186, 0.6)
    if "[bar] 在线字幕弹层打开" in player_log():
        ok("「在线搜索字幕」打开搜索弹层")
    else:
        bad("在线搜索入口没打开搜索弹层")

    # ---- 搜索：9/1 → 9/2 → 9/3 ----
    sr = wait_popup() or r
    screenshot("03-search-open", sr)
    for _ in range(60):
        sh("xdotool", "key", "BackSpace")
    sh("xdotool", "type", "--delay", "25", "testmovie")
    sh("xdotool", "key", "Return")
    time.sleep(1.0)
    searches = [m for m in ups() if m.get("f_type") == 9 and m.get("s_type") == 1]
    if searches and searches[-1].get("info") == "testmovie":
        ok("搜索框输入 + 回车发出 9/1")
    else:
        bad(f"9/1 搜索词不对：{searches}")
    sr = popup_rect() or sr
    screenshot("04-search-results", sr)
    if "收到在线字幕结果 9/1: 2 项" in player_log():
        ok("9/1 结果回填到弹层")
    else:
        bad("9/1 结果没回填")

    print(f"点第一条结果：弹层 {sr}，坐标 ({sr[0] + 160},{sr[1] + 96})")
    click(sr[0] + 160, sr[1] + 96, 0.8)
    files = [m for m in ups() if m.get("f_type") == 9 and m.get("s_type") == 2]
    if files and files[-1].get("sub_id") == "1001":
        ok("点结果发出 9/2 取文件列表")
    else:
        bad(f"9/2 请求不对：{files}")
    sr = popup_rect() or sr
    screenshot("05-search-files", sr)

    before_ack = player_log().count("9/3 返回字幕列表")
    click(sr[0] + 160, sr[1] + 96, 1.0)
    downs = [m for m in ups() if m.get("f_type") == 9 and m.get("s_type") == 3]
    if downs:
        ok("点字幕文件发出 9/3 下载")
    else:
        bad("没有发出 9/3 下载")
    if player_log().count("9/3 返回字幕列表") > before_ack:
        ok("下载回包后字幕列表更新")
    else:
        bad("下载回包没更新字幕列表")

    # ---- 调整 ----
    r = open_subtitle_popup()
    click(r[0] + 256, r[1] + 28, 0.5)
    ar = wait_popup() or r
    screenshot("06-adjust-open", ar)
    if "[bar] 字幕调整面板打开" in player_log():
        ok("「调整」打开字幕设置面板")
    else:
        bad("「调整」没反应")

    click(ar[0] + 169, ar[1] + 79, 0.5)
    if '字幕调整 延迟 → "-0.5"' in player_log():
        ok("延迟 − 生效")
    else:
        bad("延迟 − 没生效")
    click(ar[0] + 271, ar[1] + 133, 0.5)
    if '字幕调整 字号 → "110"' in player_log():
        ok("字号 + 生效")
    else:
        bad("字号 + 没生效")
    click(ar[0] + 219, ar[1] + 181, 0.5)
    click(ar[0] + 219, ar[1] + 231, 0.5)
    screenshot("07-adjust-changed", popup_rect() or ar)
    if '字幕调整 位置 → "top"' in player_log() and '字幕调整 颜色 → "yellow"' in player_log():
        ok("位置 / 颜色循环生效")
    else:
        bad("位置 / 颜色没生效")
    settings = [m.get("subtitle_setting") for m in ups()
                if m.get("f_type") == 4 and m.get("s_type") == 3]
    if any(s and "-0.5" in str(s) and "110" in str(s) for s in settings):
        ok("调整值随 4/3 上报 subtitle_setting")
    else:
        bad(f"4/3 没带上调整值：{settings[-2:]}")

    click(ar[0] + 78, ar[1] + 291, 0.5)
    if "字幕调整已重置" in player_log():
        ok("恢复默认生效")
    else:
        bad("恢复默认没生效")

    print(f"\n证据：{OUT}")
    print(f"{PASS} 通过 / {FAIL} 失败")
    player.terminate()
    mock.terminate()
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
