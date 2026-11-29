#!/usr/bin/env python3
"""用暂停画面的像素差分证明内嵌/外挂字幕确实渲染出来。"""
import json
import os
import re
import socket
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "target/release/zspace-player"
MEDIA = ROOT / "selftest/media"
OUT = Path("/tmp/subrender")
OUT.mkdir(exist_ok=True)
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin:/usr/local/bin", "HOME": os.environ.get("HOME", "/tmp")}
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
    data = dict(re.findall(r"^(\w+)=(-?\d+)$", out, re.M))
    return wid, int(data["WIDTH"]), int(data["HEIGHT"])


class Mpv:
    def __init__(self, pid):
        paths = list(Path("/tmp").glob(f"zspace-mpv-{pid}-*.sock"))
        if not paths:
            raise RuntimeError("没有找到 mpv IPC socket")
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(3)
        self.sock.connect(str(paths[0]))
        self.stream = self.sock.makefile("rwb", buffering=0)
        self.request_id = 0

    def query(self, command):
        self.request_id += 1
        request_id = self.request_id
        self.stream.write((json.dumps({"command": command, "request_id": request_id}) + "\n").encode())
        while True:
            response = json.loads(self.stream.readline())
            if response.get("request_id") == request_id:
                if response.get("error") != "success":
                    raise RuntimeError(response)
                return response.get("data")

    def close(self):
        self.stream.close()
        self.sock.close()


def wait_until(fn, timeout=12, message="条件超时"):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            value = fn()
            if value:
                return value
        except (OSError, RuntimeError, ValueError, IndexError):
            pass
        time.sleep(0.1)
    raise RuntimeError(message)


def capture(name, wid, width, height):
    sh("xdotool", "mousemove", "5", "5")
    time.sleep(0.5)
    path = OUT / f"{name}.png"
    result = sh("import", "-window", wid, str(path))
    if result.returncode != 0:
        raise RuntimeError(result.stderr)
    crop = f"{width}x160+0+{max(0, height - 190)}"
    sh("convert", str(path), "-crop", crop, "+repage", str(OUT / f"{name}-crop.png"))
    return OUT / f"{name}-crop.png"


def changed_pixels(a, b):
    result = sh("convert", str(a), str(b), "-compose", "difference", "-composite",
                "-colorspace", "Gray", "-threshold", "3%", "-format", "%[fx:mean]", "info:")
    return float(result.stdout.strip() or 0)


def run_case(name, port, embedded_only, expected):
    case_dir = OUT / name
    case_dir.mkdir(exist_ok=True)
    log_path = case_dir / "player.log"
    mock_log = case_dir / "mock.jsonl"
    cmd = ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
           "--media", "multitrack.mkv", "--port", str(port), "--close-after", "90",
           "--log", str(mock_log)]
    if embedded_only:
        cmd.append("--embedded-only")
    mock = subprocess.Popen(cmd, stdout=open(case_dir / "mock.out", "w"),
                            stderr=subprocess.STDOUT, env=ENV)
    player = None
    mpv = None
    try:
        wait_until(lambda: '"event": "ready"' in (case_dir / "mock.out").read_text(errors="replace"),
                   message="假主进程未就绪")
        enc = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": port}},
                                            separators=(",", ":")))
        player = subprocess.Popen([str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=t"],
                                  stdout=subprocess.DEVNULL, stderr=open(log_path, "w"), env=ENV)
        wid, width, height = wait_until(lambda: geometry(), message="播放器窗口未出现")
        wait_until(lambda: list(Path("/tmp").glob(f"zspace-mpv-{player.pid}-*.sock")),
                   message="mpv IPC socket 未出现")
        mpv = Mpv(player.pid)
        wait_until(lambda: (mpv.query(["get_property", "time-pos"]) or 0) >= 2.5,
                   timeout=20, message="播放位置未到 2.5 秒")
        sh("xdotool", "key", "--window", wid, "space")
        wait_until(lambda: mpv.query(["get_property", "pause"]) is True,
                   message="播放器没有暂停")
        time.sleep(0.4)

        images = []
        for i, wanted in enumerate(expected):
            previous_log = log_path.read_text(errors="replace")
            if i:
                sh("xdotool", "key", "--window", wid, "s")
            def reached():
                if not wanted:
                    current_log = log_path.read_text(errors="replace")
                    recent = current_log[len(previous_log):]
                    return "（已关闭）" if "字幕 → 关闭" in recent else ""
                text = mpv.query(["get_property", "sub-text"]) or ""
                return text if wanted in text else ""

            try:
                actual = wait_until(reached, timeout=10, message=f"第 {i} 项字幕未切换")
            except RuntimeError:
                current_log = log_path.read_text(errors="replace")
                bad(f"{name} 第 {i} 项最近日志：{current_log[len(previous_log):]!r}")
                raise
            if wanted not in actual:
                bad(f"{name} 第 {i} 项字幕文本不对：期望 {wanted!r}，实际 {actual!r}")
            else:
                ok(f"{name} 第 {i} 项字幕文本：{actual}")
            images.append(capture(f"{name}-{i}", wid, width, height))

        for i in range(len(images) - 1):
            delta = changed_pixels(images[i], images[i + 1])
            if delta > 0.0002:
                ok(f"{name} 画面 {i}→{i + 1} 字幕像素变化 {delta:.6f}")
            else:
                bad(f"{name} 画面 {i}→{i + 1} 没有可见字幕变化：{delta:.6f}")
        off_delta = changed_pixels(images[0], images[-1])
        if off_delta > 0.0002:
            ok(f"{name} 开/关字幕画面差异 {off_delta:.6f}")
        else:
            bad(f"{name} 开/关字幕画面无差异：{off_delta:.6f}")
    except Exception as exc:
        bad(f"{name} 执行失败：{exc}")
    finally:
        if mpv:
            mpv.close()
        if player and player.poll() is None:
            player.terminate()
        if mock.poll() is None:
            mock.terminate()
        if player:
            player.wait(timeout=5)
        mock.wait(timeout=5)
        time.sleep(0.4)


def main():
    for pid in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", "-9", pid)
    time.sleep(0.3)
    run_case("embedded", 13898, True,
             ["English subtitle line one", "中文字幕一号", ""])
    run_case("external", 13899, False,
             ["外挂字幕（12/2）", "English subtitle line one", "中文字幕一号", ""])
    print(f"\n证据：{OUT}")
    print(f"{PASS} 通过 / {FAIL} 失败")
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
