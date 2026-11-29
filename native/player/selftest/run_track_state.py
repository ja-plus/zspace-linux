#!/usr/bin/env python3
"""回归：音轨真实选中态、区域刷新保留选择、播放器重启恢复选择。"""
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MEDIA = ROOT / "selftest/media"
BIN = ROOT / "target/release/zspace-player"
PORT = int(os.environ.get("TRACK_STATE_PORT", "14923"))
OUT = Path(os.environ.get("TRACK_STATE_OUT", "/tmp/zspace-track-state"))
ENV = dict(os.environ, DISPLAY=os.environ.get("DISPLAY", ":0"))
FAILURES = []
ACTIVE_PID = None


def run(*cmd):
    return subprocess.run(cmd, capture_output=True, text=True, env=ENV)


def check(condition, message):
    print(f"[{'PASS' if condition else 'FAIL'}] {message}", flush=True)
    if not condition:
        FAILURES.append(message)


def geometry():
    global ACTIVE_PID
    if ACTIVE_PID is None:
        return None
    out = run("xdotool", "search", "--class", "ZspacePlayer").stdout.split()
    for wid in out:
        owner = run("xprop", "-id", wid, "_NET_WM_PID").stdout
        if f"= {ACTIVE_PID}" not in owner:
            continue
        out = run("xdotool", "getwindowgeometry", "--shell", wid).stdout
        values = dict(re.findall(r"^(\w+)=(-?\d+)$", out, re.M))
        return wid, int(values["X"]), int(values["Y"]), int(values["WIDTH"]), int(values["HEIGHT"])
    return None


def click(x, y, wait=0.7):
    run("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.15)
    run("xdotool", "click", "1")
    time.sleep(wait)


def dismiss(rect):
    click(rect[1] + 100, rect[2] + 100, 0.5)


def popup(rect):
    out = run("xwininfo", "-root", "-children").stdout
    candidates = []
    for line in out.splitlines():
        match = re.search(r"\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)\s+\+", line)
        if not match or int(match.group(1)) != 320:
            continue
        x, y, height = (int(match.group(i)) for i in (3, 4, 2))
        if rect[1] <= x < rect[1] + rect[3]:
            candidates.append((abs(y + height - rect[2]), x, y, height))
    if not candidates:
        return None
    _, x, y, height = min(candidates)
    return x, y, height


def open_menu(rect, kind):
    wid, x, y, w, h = rect
    run("xdotool", "windowactivate", "--sync", wid)
    offset = 196 if kind == "audio" else 252
    click(x + w - offset, y + h - 33)
    for _ in range(30):
        found = popup(rect)
        if found:
            return found
        time.sleep(0.1)
    raise AssertionError(f"{kind} 弹层未打开")


def pixel(png, x, y):
    out = run("convert", str(png), "-format", f"%[pixel:p{{{x},{y}}}]", "info:").stdout
    match = re.search(r"srgb\((\d+),(\d+),(\d+)\)", out)
    if not match:
        match = re.search(r"#([0-9a-fA-F]{6})", out)
        if match:
            return tuple(int(match.group(1)[i:i + 2], 16) for i in (0, 2, 4))
        raise AssertionError(f"无法读取像素: {out}")
    return tuple(int(value) for value in match.groups())


def selected_rows(png, top, count):
    result = []
    for row in range(count):
        red, green, blue = pixel(png, 24, int(top + row * 46 + 27))
        result.append(blue > 150 and red < 120 and green < 150)
    return result


class Mpv:
    def __init__(self, player_pid):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(3)
        path = next(Path("/tmp").glob(f"zspace-mpv-{player_pid}-*.sock"), None)
        if path is None:
            raise AssertionError("没有找到 mpv IPC socket")
        self.sock.connect(str(path))
        self.stream = self.sock.makefile("rwb", buffering=0)
        self.request_id = 0

    def query(self, command):
        self.request_id += 1
        request = {"command": command, "request_id": self.request_id}
        self.stream.write((json.dumps(request) + "\n").encode())
        while True:
            response = json.loads(self.stream.readline())
            if response.get("request_id") == self.request_id:
                if response.get("error") != "success":
                    raise AssertionError(response)
                return response.get("data")

    def close(self):
        self.stream.close()
        self.sock.close()


def start_player(config_dir, log_path):
    global ACTIVE_PID
    encoded = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                           separators=(",", ":")))
    env = dict(ENV, XDG_CONFIG_HOME=str(config_dir))
    process = subprocess.Popen(
        [str(BIN), encoded, "1", "1500,650", "zspace", "zh", "username=track-test"],
        stdout=subprocess.DEVNULL, stderr=open(log_path, "a"), env=env,
    )
    ACTIVE_PID = process.pid
    for _ in range(100):
        rect = geometry()
        if rect and rect[0] and process.poll() is None:
            return process, rect
        time.sleep(0.1)
    raise AssertionError("播放器窗口未启动")


def stop_process(process):
    global ACTIVE_PID
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    if ACTIVE_PID == process.pid:
        ACTIVE_PID = None


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    config_dir = Path(tempfile.mkdtemp(prefix="zspace-track-config-"))
    mock_log = OUT / "mock.jsonl"
    player_log = OUT / "player.log"
    for path in (mock_log, player_log):
        path.unlink(missing_ok=True)
    mock = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
         "--media", "multitrack.mkv", "--port", str(PORT), "--close-after", "100",
         "--initial-audio-index", "9", "--region-refresh-at", "12",
         "--log", str(mock_log)],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV,
    )
    player = None
    try:
        for _ in range(50):
            if '"event": "ready"' in (OUT / "mock.out").read_text(errors="replace"):
                break
            time.sleep(0.1)
        else:
            raise AssertionError("假主进程未就绪")

        player, rect = start_player(config_dir, player_log)
        time.sleep(4)
        rect = geometry()
        mpv = Mpv(player.pid)
        tracks = mpv.query(["get_property", "track-list"])
        audio = [track for track in tracks if track["type"] == "audio"]
        check(len(audio) == 2 and sum(bool(track.get("selected")) for track in audio) == 1,
              "mpv 返回两条音轨且恰有一条选中")
        popup_rect = open_menu(rect, "audio")
        png = OUT / "audio-default.png"
        run("import", "-window", "root", str(png))
        run("convert", str(png), "-crop", f"320x{popup_rect[2]}+{popup_rect[0]}+{popup_rect[1]}",
            "+repage", str(OUT / "audio-default-crop.png"))
        rows = selected_rows(OUT / "audio-default-crop.png", 8, 2)
        check(sum(rows) == 1, f"默认音轨弹层恰有一条勾选: {rows}")
        run("xdotool", "key", "--window", rect[0], "a")
        time.sleep(2.5)
        check(mpv.query(["get_property", "aid"]) == audio[1]["id"], "切到第二条音轨后引擎选中中文轨")

        rect = geometry()
        popup_rect = open_menu(rect, "subtitle")
        png = OUT / "subtitle-before.png"
        run("import", "-window", "root", str(png))
        run("convert", str(png), "-crop", f"320x{popup_rect[2]}+{popup_rect[0]}+{popup_rect[1]}",
            "+repage", str(OUT / "subtitle-before-crop.png"))
        run("xdotool", "key", "--window", rect[0], "s")
        time.sleep(1.5)
        sub_tracks = [track for track in mpv.query(["get_property", "track-list"]) if track["type"] == "sub"]
        embedded = [track for track in sub_tracks if not track.get("external")]
        selected_sub = [track for track in sub_tracks if track.get("selected")]
        check(bool(embedded) and any(track["id"] == embedded[0]["id"] for track in selected_sub),
              "切换字幕后引擎选中新的字幕轨")
        preference_path = config_dir / "zspace/track-preferences.json"
        preference = json.loads(preference_path.read_text())
        check(preference["subtitle_index"] == 0 and preference["audio_index"] == 1,
              f"用户音轨/字幕选择已保存: {preference}")

        deadline = time.time() + 12
        while time.time() < deadline:
            if "REGION-REFRESH" in player_log.read_text(errors="replace"):
                break
            time.sleep(0.2)
        time.sleep(3)
        check(mpv.query(["get_property", "aid"]) == audio[1]["id"], "区域刷新后仍保持用户音轨")
        sub_tracks = [track for track in mpv.query(["get_property", "track-list"]) if track["type"] == "sub"]
        embedded = [track for track in sub_tracks if not track.get("external")]
        selected_sub = [track for track in sub_tracks if track.get("selected")]
        check(bool(embedded) and any(track["id"] == embedded[0]["id"] for track in selected_sub),
              "区域刷新后仍保持用户字幕")
        mpv.close()

        stop_process(player)
        player = None
        player, rect = start_player(config_dir, player_log)
        time.sleep(4)
        mpv = Mpv(player.pid)
        audio = [track for track in mpv.query(["get_property", "track-list"]) if track["type"] == "audio"]
        selected_audio = [track for track in audio if track.get("selected")]
        check(len(selected_audio) == 1 and selected_audio[0]["id"] == audio[1]["id"],
              "播放器重启后恢复用户音轨")
        sub_tracks = [track for track in mpv.query(["get_property", "track-list"]) if track["type"] == "sub"]
        embedded = [track for track in sub_tracks if not track.get("external")]
        selected_sub = [track for track in sub_tracks if track.get("selected")]
        check(bool(embedded) and any(track["id"] == embedded[0]["id"] for track in selected_sub),
              "播放器重启后恢复用户字幕")
        mpv.close()
    finally:
        if player is not None:
            stop_process(player)
        stop_process(mock)
        shutil.rmtree(config_dir, ignore_errors=True)
    print(f"证据: {OUT}")
    print(f"{len(FAILURES)} 失败")
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(main())
