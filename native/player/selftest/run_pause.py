#!/usr/bin/env python3
"""真实键盘焦点下的空格暂停/恢复回归测试。"""

import hashlib
import json
import os
import re
import signal
import socket
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "target/release/zspace-player"
MEDIA = ROOT / "selftest/media/multitrack.mkv"
OUT = Path("/tmp/zspace-pause")
OUT.mkdir(exist_ok=True)

PASS = FAIL = 0


def check(name, condition, detail=""):
    global PASS, FAIL
    if condition:
        PASS += 1
        print(f"[PASS] {name}" + (f"：{detail}" if detail else ""))
    else:
        FAIL += 1
        print(f"[FAIL] {name}" + (f"：{detail}" if detail else ""))


def run(*args, **kwargs):
    return subprocess.run(args, capture_output=True, text=True, **kwargs)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def mpv_get(player_pid, prop):
    path = f"/tmp/zspace-mpv-{player_pid}-0.sock"
    with socket.socket(socket.AF_UNIX) as sock:
        sock.connect(path)
        stream = sock.makefile("rwb", buffering=0)
        stream.write((json.dumps({"command": ["get_property", prop], "request_id": 1}) + "\n").encode())
        reply = json.loads(stream.readline())
    if reply.get("error") != "success":
        raise RuntimeError(f"mpv {prop}: {reply}")
    return reply.get("data")


def wait_for(player_pid, prop, predicate, timeout=8):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            last = mpv_get(player_pid, prop)
            if predicate(last):
                return last
        except (FileNotFoundError, ConnectionRefusedError, RuntimeError, json.JSONDecodeError):
            pass
        time.sleep(0.1)
    raise RuntimeError(f"等待 mpv {prop} 超时，最后值={last!r}")


def find_pause_window(player_window):
    geometry = dict(re.findall(r"^(\w+)=(-?\d+)$",
        run("xdotool", "getwindowgeometry", "--shell", player_window).stdout, re.M))
    target_x = int(geometry["X"]) + int(geometry["WIDTH"]) // 2
    target_y = int(geometry["Y"]) + (int(geometry["HEIGHT"]) - 66) // 2
    candidates = []
    for line in run("xwininfo", "-root", "-children").stdout.splitlines():
        match = re.search(r"(0x[0-9a-f]+).*?\s96x96\s*\+(-?\d+)\+(-?\d+)", line)
        if not match:
            continue
        window, x, y = match.group(1), int(match.group(2)), int(match.group(3))
        info = run("xwininfo", "-id", window).stdout
        if "Map State: IsViewable" not in info:
            continue
        distance = abs(x + 48 - target_x) + abs(y + 48 - target_y)
        candidates.append((distance, window, x + 48, y + 48))
    if not candidates:
        raise RuntimeError("未找到居中的暂停按钮窗口")
    _, window, center_x, center_y = min(candidates)
    return window, center_x, center_y


def wait_for_pause_window(player_window, timeout=3):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            return find_pause_window(player_window)
        except RuntimeError:
            time.sleep(0.05)
    raise RuntimeError("暂停后中央按钮未出现")


def screenshot_hash(window, name):
    path = OUT / name
    run("import", "-window", window, str(path))
    return hashlib.sha256(path.read_bytes()).hexdigest()


def stop_group(proc):
    if proc.poll() is None:
        os.killpg(proc.pid, signal.SIGTERM)
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()


def main():
    if not MEDIA.exists():
        print(f"缺样片：{MEDIA}（先跑 run_selftest.sh）")
        return 1
    if os.environ.get("SKIP_BUILD") != "1":
        build = run("cargo", "build", "--release", cwd=ROOT)
        if build.returncode:
            print(build.stdout + build.stderr)
            return 1

    port = free_port()
    mock_log = open(OUT / "mock.out", "w")
    player_log = open(OUT / "player.log", "w")
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA.parent),
         "--media", MEDIA.name, "--port", str(port), "--close-after", "60",
         "--log", str(OUT / "mock.jsonl")],
        stdout=mock_log, stderr=subprocess.STDOUT, start_new_session=True)
    player = None
    result = 1
    try:
        time.sleep(1)
        encoded = urllib.parse.quote(json.dumps(
            {"server": {"ip": "127.0.0.1", "port": port}}, separators=(",", ":")))
        player = subprocess.Popen(
            [str(BIN), encoded, "1", "960,540", "zspace", "zh", "username=pause-test"],
            stdout=subprocess.DEVNULL, stderr=player_log, start_new_session=True)

        deadline = time.monotonic() + 10
        wid = ""
        while time.monotonic() < deadline:
            found = run("xdotool", "search", "--onlyvisible", "--pid", str(player.pid)).stdout.split()
            if found:
                wid = found[0]
                break
            time.sleep(0.1)
        if not wid:
            raise RuntimeError("未找到测试播放器窗口")

        wait_for(player.pid, "time-pos", lambda value: isinstance(value, (int, float)) and value > 1.0)
        before = mpv_get(player.pid, "time-pos")
        time.sleep(0.6)
        advanced = mpv_get(player.pid, "time-pos")
        check("空格前正常播放", mpv_get(player.pid, "pause") is False and advanced > before + 0.2,
              f"{before:.2f}s → {advanced:.2f}s")

        run("xdotool", "windowactivate", "--sync", wid)
        run("xdotool", "windowfocus", "--sync", wid)
        focused = run("xdotool", "getwindowfocus").stdout.strip()
        check("真实键盘焦点在测试播放器", focused == wid, f"focus={focused} window={wid}")
        run("xdotool", "key", "--clearmodifiers", "space")
        wait_for(player.pid, "pause", lambda value: value is True)
        paused_at = mpv_get(player.pid, "time-pos")
        time.sleep(0.7)
        still_at = mpv_get(player.pid, "time-pos")
        check("按空格暂停且进度停止", abs(still_at - paused_at) < 0.15,
              f"{paused_at:.2f}s → {still_at:.2f}s")

        pause_window, center_x, center_y = wait_for_pause_window(wid)
        check("暂停时画面中央出现大暂停按钮", True, f"window={pause_window}")
        geometry = dict(re.findall(r"^(\w+)=(-?\d+)$",
            run("xdotool", "getwindowgeometry", "--shell", wid).stdout, re.M))
        away_x = int(geometry["X"]) + 20
        away_y = int(geometry["Y"]) + 20
        run("xdotool", "mousemove", "--sync", str(away_x), str(away_y))
        time.sleep(0.2)
        normal_hash = screenshot_hash(pause_window, "pause-icon.png")
        run("xdotool", "mousemove", "--sync", str(center_x), str(center_y))
        time.sleep(0.2)
        hover_hash = screenshot_hash(pause_window, "play-icon.png")
        check("鼠标悬浮暂停符号变成播放符号", normal_hash != hover_hash)
        run("xdotool", "mousemove", "--sync", str(away_x), str(away_y))
        time.sleep(0.2)
        restored_hash = screenshot_hash(pause_window, "pause-icon-restored.png")
        check("鼠标移开后恢复暂停符号", restored_hash == normal_hash)

        run("xdotool", "key", "--clearmodifiers", "space")
        wait_for(player.pid, "pause", lambda value: value is False)
        resumed_at = mpv_get(player.pid, "time-pos")
        time.sleep(0.6)
        after_resume = mpv_get(player.pid, "time-pos")
        check("再按空格恢复播放", after_resume > resumed_at + 0.2,
              f"{resumed_at:.2f}s → {after_resume:.2f}s")

        run("xdotool", "key", "--clearmodifiers", "space")
        wait_for(player.pid, "pause", lambda value: value is True)
        pause_window, center_x, center_y = wait_for_pause_window(wid)
        run("xdotool", "mousemove", "--sync", str(center_x), str(center_y))
        time.sleep(0.2)
        run("xdotool", "click", "1")
        wait_for(player.pid, "pause", lambda value: value is False)
        clicked_at = mpv_get(player.pid, "time-pos")
        time.sleep(0.6)
        after_click = mpv_get(player.pid, "time-pos")
        check("点击中央播放符号恢复播放", after_click > clicked_at + 0.2,
              f"{clicked_at:.2f}s → {after_click:.2f}s")

        run("import", "-window", wid, str(OUT / "player.png"))
        result = 0 if FAIL == 0 else 1
    finally:
        if player is not None:
            stop_group(player)
        stop_group(mock)
        mock_log.close()
        player_log.close()
        log = (OUT / "player.log").read_text(encoding="utf-8", errors="replace")
        count = log.count("暂停状态切换")
        check("暂停/恢复日志各两条", count == 4, f"count={count}")
        print(f"\n{PASS} 通过 / {FAIL} 失败；证据：{OUT}")
    return result


if __name__ == "__main__":
    sys.exit(main())
