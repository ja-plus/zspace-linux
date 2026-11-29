#!/usr/bin/env python3
"""Windows-parity runtime checks for window, metadata, clipboard and 360 controls."""
import ctypes
import ctypes.util
import json
import os
import re
import socket
import subprocess
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "target/release/zspace-player"
MEDIA = ROOT / "selftest/media"
OUT = Path("/tmp/parity")
PORT = 13941
ENV = {"DISPLAY": ":0", "PATH": "/usr/bin:/bin:/usr/local/bin"}
PASS = FAIL = 0
PLAYER = MOCK = None


def ok(message):
    global PASS
    PASS += 1
    print(f"[PASS] {message}")


def bad(message):
    global FAIL
    FAIL += 1
    print(f"[FAIL] {message}")


def check(condition, message):
    (ok if condition else bad)(message)


def sh(*args):
    return subprocess.run(args, capture_output=True, text=True, env=ENV)


def geometry():
    ids = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()
    if not ids:
        raise RuntimeError("player window not found")
    wid = ids[0]
    output = sh("xdotool", "getwindowgeometry", "--shell", wid).stdout
    values = dict(re.findall(r"^(\w+)=(-?\d+)$", output, re.M))
    return wid, int(values["X"]), int(values["Y"]), int(values["WIDTH"]), int(values["HEIGHT"])


def map_state(wid):
    output = sh("xwininfo", "-id", wid).stdout
    match = re.search(r"Map State:\s*(\S+)", output)
    return match.group(1) if match else "?"


def popup_rect(width, height, min_height=None):
    output = sh("xwininfo", "-root", "-children").stdout
    for line in output.splitlines():
        match = re.search(r"(0x[0-9a-f]+)\s.*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)\s+\+", line)
        if not match or int(match.group(2)) != width:
            continue
        actual_height = int(match.group(3))
        if actual_height != height and not (min_height is not None and actual_height >= min_height):
            continue
        info = sh("xwininfo", "-id", match.group(1)).stdout
        if "IsViewable" in info:
            return tuple(int(match.group(i)) for i in (4, 5)) + (width, actual_height)
    return None


def popup(width, height):
    rect = popup_rect(width, height)
    return rect[:2] if rect else None


def click(x, y, wait=0.35):
    sh("xdotool", "mousemove", "--sync", str(x), str(y))
    time.sleep(0.08)
    sh("xdotool", "click", "1")
    time.sleep(wait)


def key(name, wait=0.35):
    sh("xdotool", "key", "--clearmodifiers", name)
    time.sleep(wait)


def activate():
    wid, x, y, w, h = geometry()
    sh("xdotool", "windowactivate", "--sync", wid)
    sh("xdotool", "windowraise", wid)
    sh("xdotool", "mousemove", "--sync", str(x + w // 2), str(y + h // 2))
    time.sleep(0.2)
    return wid, x, y, w, h


def mpv_socket():
    for _ in range(80):
        paths = list(Path("/tmp").glob(f"zspace-mpv-{PLAYER.pid}-*.sock"))
        if paths:
            return paths[0]
        time.sleep(0.1)
    raise RuntimeError("mpv socket not found")


def mpv_command(sock_path, command, request_id):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(3)
        sock.connect(str(sock_path))
        sock.sendall((json.dumps({"command": command, "request_id": request_id}) + "\n").encode())
        with sock.makefile("rb") as reader:
            while True:
                line = reader.readline()
                if not line:
                    raise RuntimeError("mpv closed IPC")
                message = json.loads(line)
                if message.get("request_id") == request_id:
                    if message.get("error") != "success":
                        raise RuntimeError(message.get("error"))
                    return message.get("data")


def vf_parameter(value, name):
    if isinstance(value, list):
        for entry in value:
            if isinstance(entry, dict) and str(entry.get("name", "")).startswith("v360"):
                return str(entry.get("params", {}).get(name))
    return ""


def read_clipboard(timeout=3):
    x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
    display_t = ctypes.c_void_p
    window_t = ctypes.c_ulong
    atom_t = ctypes.c_ulong
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = display_t
    x11.XDefaultRootWindow.argtypes = [display_t]
    x11.XDefaultRootWindow.restype = window_t
    x11.XInternAtom.argtypes = [display_t, ctypes.c_char_p, ctypes.c_int]
    x11.XInternAtom.restype = atom_t
    x11.XCreateSimpleWindow.argtypes = [display_t, window_t, ctypes.c_int, ctypes.c_int,
                                       ctypes.c_uint, ctypes.c_uint, ctypes.c_uint,
                                       ctypes.c_ulong, ctypes.c_ulong]
    x11.XCreateSimpleWindow.restype = window_t
    x11.XConvertSelection.argtypes = [display_t, atom_t, atom_t, atom_t, window_t, atom_t]
    x11.XFlush.argtypes = [display_t]
    x11.XPending.argtypes = [display_t]
    x11.XPending.restype = ctypes.c_int
    x11.XNextEvent.argtypes = [display_t, ctypes.c_void_p]
    x11.XGetWindowProperty.argtypes = [display_t, window_t, atom_t, ctypes.c_long,
                                      ctypes.c_long, ctypes.c_int, atom_t,
                                      ctypes.POINTER(atom_t), ctypes.POINTER(ctypes.c_int),
                                      ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong),
                                      ctypes.POINTER(ctypes.POINTER(ctypes.c_ubyte))]
    x11.XFree.argtypes = [ctypes.c_void_p]
    x11.XDestroyWindow.argtypes = [display_t, window_t]
    x11.XCloseDisplay.argtypes = [display_t]

    class Selection(ctypes.Structure):
        _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong),
                    ("send_event", ctypes.c_int), ("display", ctypes.c_void_p),
                    ("window", window_t), ("selection", atom_t),
                    ("target", atom_t), ("property", atom_t), ("time", atom_t)]

    class Event(ctypes.Union):
        _fields_ = [("selection", Selection), ("pad", ctypes.c_long * 24)]

    display = x11.XOpenDisplay(None)
    if not display:
        raise RuntimeError("XOpenDisplay failed")
    try:
        requestor = x11.XCreateSimpleWindow(display, x11.XDefaultRootWindow(display),
                                            0, 0, 1, 1, 0, 0, 0)
        clipboard = x11.XInternAtom(display, b"CLIPBOARD", 0)
        utf8 = x11.XInternAtom(display, b"UTF8_STRING", 0)
        prop = x11.XInternAtom(display, b"PARITY_CLIP", 0)
        x11.XConvertSelection(display, clipboard, utf8, prop, requestor, 0)
        x11.XFlush(display)
        deadline = time.time() + timeout
        selected_property = 0
        while time.time() < deadline:
            while x11.XPending(display):
                event = Event()
                x11.XNextEvent(display, ctypes.byref(event))
                if event.selection.type == 31:
                    selected_property = event.selection.property
            if selected_property:
                break
            time.sleep(0.03)
        if not selected_property:
            raise RuntimeError("SelectionNotify timeout")
        actual_type = atom_t()
        actual_format = ctypes.c_int()
        count = ctypes.c_ulong()
        remaining = ctypes.c_ulong()
        data = ctypes.POINTER(ctypes.c_ubyte)()
        status = x11.XGetWindowProperty(display, requestor, selected_property, 0, 65536, 0,
                                       atom_t(), ctypes.byref(actual_type),
                                       ctypes.byref(actual_format), ctypes.byref(count),
                                       ctypes.byref(remaining), ctypes.byref(data))
        if status or not data:
            raise RuntimeError(f"XGetWindowProperty failed: {status}")
        try:
            return ctypes.string_at(data, count.value).decode("utf-8")
        finally:
            x11.XFree(data)
            x11.XDestroyWindow(display, requestor)
    finally:
        x11.XCloseDisplay(display)


def mock_messages(kind, subtype):
    path = OUT / "mock.jsonl"
    if not path.exists():
        return []
    messages = []
    for line in path.read_text(errors="replace").splitlines():
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue
        message = entry.get("msg", {})
        if entry.get("dir") == "player->main" and message.get("f_type") == kind and message.get("s_type") == subtype:
            messages.append(message)
    return messages


def cleanup_players():
    for pid in sh("pgrep", "-x", "zspace-player").stdout.split():
        sh("kill", pid)
    pattern = f"^{ROOT}/target/release/mpv/bin/mpv --idle=yes"
    for pid in sh("pgrep", "-f", pattern).stdout.split():
        sh("kill", pid)


def prepare_media():
    directory = OUT / "media"
    directory.mkdir(parents=True, exist_ok=True)
    for source in MEDIA.glob("*.mkv"):
        target = directory / source.name
        if not target.exists():
            target.write_bytes(source.read_bytes())
    for source in MEDIA.glob("*.srt"):
        (directory / source.name).write_bytes(source.read_bytes())
    long = directory / "long.mkv"
    if not long.exists():
        subprocess.run(["ffmpeg", "-y", "-v", "error", "-stream_loop", "1", "-i",
                        str(MEDIA / "multitrack.mkv"), "-c", "copy", str(long)], check=True)
    return directory


def main():
    global PLAYER, MOCK
    OUT.mkdir(exist_ok=True)
    for path in OUT.glob("*.log"):
        path.unlink()
    (OUT / "mock.jsonl").unlink(missing_ok=True)
    Path("/tmp/zspace-mpv.log").unlink(missing_ok=True)
    cleanup_players()
    time.sleep(0.4)
    media_dir = prepare_media()
    MOCK = subprocess.Popen(
        ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(media_dir),
         "--media", "long.mkv", "--nas-language", "jpn", "--port", str(PORT), "--close-after", "180",
         "--log", str(OUT / "mock.jsonl")],
        stdout=open(OUT / "mock.out", "w"), stderr=subprocess.STDOUT, env=ENV)
    time.sleep(1.2)
    encoded = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                           separators=(",", ":")))
    log = open(OUT / "player.log", "w")
    PLAYER = subprocess.Popen([str(BIN), encoded, "1", "1080,720", "zspace", "zh", "username=t"],
                              stdout=subprocess.DEVNULL, stderr=log, env=ENV)
    try:
        time.sleep(4)
        wid, x, y, w, h = activate()
        sock_path = mpv_socket()
        request_id = 1
        position = mpv_command(sock_path, ["get_property", "time-pos"], request_id)
        request_id += 1
        check(float(position) > 1.0, f"播放时钟持续前进（实际 {position}s）")
        for prop, expected in [("hwdec", "auto-safe"), ("demuxer", "")]:
            value = mpv_command(sock_path, ["get_property", prop], request_id)
            request_id += 1
            check(value == expected or (isinstance(value, list) and expected in value),
                  f"mpv {prop} 使用真实属性值 {expected}（实际 {value}）")
        vo = mpv_command(sock_path, ["get_property", "vo"], request_id)
        request_id += 1
        check("gpu" in str(vo), f"mpv 视频输出为 GPU 路径（实际 {vo}）")
        mpv_command(sock_path, ["set", "brightness", "0.10"], request_id)
        request_id += 1
        time.sleep(0.3)
        brightness = mpv_command(sock_path, ["get_property", "brightness"], request_id)
        request_id += 1
        check(abs(float(brightness) - 0.10) < 0.01, "mpv 图像调节属性可写可读")
        mpv_command(sock_path, ["set", "brightness", "0"], request_id)
        request_id += 1

        before = (w, h)
        key("ctrl+w", 0.8)
        state = sh("xprop", "-id", wid, "_NET_WM_STATE").stdout
        check("MAXIMIZED" in state, "Ctrl+W 发送 EWMH 最大化状态")
        key("ctrl+w", 0.8)
        key("ctrl+shift+s", 0.8)
        _, _, _, small_w, small_h = geometry()
        check(small_w < before[0] and small_h < before[1], "Ctrl+Shift+S 切入小窗")
        key("ctrl+shift+s", 0.8)
        _, _, _, restored_w, _ = geometry()
        key("ctrl+plus", 0.6)
        _, _, _, zoom_w, _ = geometry()
        check(zoom_w > restored_w, "Ctrl+加减号放大窗口")
        key("ctrl+minus", 0.6)

        key("alt+d", 0.4)
        visible = sh("xdotool", "search", "--onlyvisible", "--class", "ZspacePlayer").stdout.split()
        check(not visible, "Alt+D 老板键隐藏窗口")
        key("alt+d", 0.6)
        visible = sh("xdotool", "search", "--onlyvisible", "--class", "ZspacePlayer").stdout.split()
        check(wid in visible, "Alt+D 全局恢复老板键窗口")

        _, x, y, w, h = activate()
        panel_x = x + (w - 720) // 2
        panel_y = y + (h - 490) // 2
        group_h = (490 - 130) / 11
        click(x + w - 140, y + h - 31, 0.6)
        check(popup(720, 490) is not None, "设置面板可打开")
        click(panel_x + 80, panel_y + int(95.5 + 10 * group_h), 0.4)
        click(panel_x + 638, panel_y + 170, 0.9)
        vf = mpv_command(sock_path, ["get_property", "vf"], request_id)
        request_id += 1
        check("v360" in str(vf), "360° 开关把 v360 滤镜写入 mpv")
        click(panel_x + 628, panel_y + 215, 0.8)
        vf = mpv_command(sock_path, ["get_property", "vf"], request_id)
        request_id += 1
        check(vf_parameter(vf, "yaw") not in ("", "None") and abs(float(vf_parameter(vf, "yaw")) - 5) < 0.01,
              f"360° 航向步进器更新滤镜参数（实际 {vf_parameter(vf, 'yaw')}）")
        click(panel_x + 674, panel_y + 28, 0.3)
        if popup(720, 490) is not None:
            click(x + w // 2, y + h // 2, 0.4)
        check(popup(720, 490) is None, "关闭设置面板后开始画面拖动")
        sh("xdotool", "mousemove", "--sync", str(x + 400), str(y + 220))
        sh("xdotool", "mousedown", "1")
        time.sleep(0.2)
        sh("xdotool", "mousemove", "--sync", str(x + 450), str(y + 235))
        time.sleep(0.15)
        sh("xdotool", "mousemove", "--sync", str(x + 500), str(y + 250))
        time.sleep(0.15)
        sh("xdotool", "mouseup", "1")
        time.sleep(0.5)
        vf = mpv_command(sock_path, ["get_property", "vf"], request_id)
        request_id += 1
        check(vf_parameter(vf, "yaw") not in ("", "None") and abs(float(vf_parameter(vf, "yaw")) - 25) < 0.01,
              f"360° 画面拖动更新航向（实际 {vf_parameter(vf, 'yaw')}）")

        key("ctrl+i", 0.5)
        info = popup_rect(420, 410, 410)
        check(info is not None, "Ctrl+I 打开真实视频信息面板")
        if info:
            ix, iy, _, ih = info
            sh("import", "-window", "root", str(OUT / "info-panel.png"))
            click(ix + 30, iy + 150, 0.3)
            check(popup_rect(420, 410, 410) is not None, "点击视频信息空白处不关闭")
            click(ix + 344, iy + ih - 32, 0.6)
            check(popup_rect(420, 410, 410) is not None, "复制全部信息后面板保持打开")
            try:
                text = read_clipboard()
                check("标题：" in text and "引擎：" in text, "复制按钮写入系统 CLIPBOARD")
                check(re.search(r"视频码率：\d+\.\d{2} Mbps", text) is not None,
                      "复制的视频码率使用 Mbps")
                check(re.search(r"文件大小：\d+\.\d{2} (MB|GB)", text) is not None,
                      "复制的文件大小使用 MB/GB")
            except Exception as error:
                bad(f"读取系统剪贴板失败：{error}")
            click(x + 20, y + 20, 0.3)
            check(popup_rect(420, 410, 410) is not None, "点击面板外不关闭视频信息")
            click(ix + 391, iy + 27, 0.3)
            check(popup_rect(420, 410, 410) is None, "视频信息关闭叉可关闭面板")

        _, x, y, w, h = activate()
        panel_x = x + (w - 720) // 2
        panel_y = y + (h - 490) // 2
        click(x + w - 140, y + h - 31, 0.5)
        click(panel_x + 80, panel_y + int(95.5 + 6 * group_h), 0.3)
        click(panel_x + 638, panel_y + 140, 0.4)
        paused = mpv_command(sock_path, ["get_property", "pause"], request_id)
        request_id += 1
        key("space", 0.3)
        paused_after = mpv_command(sock_path, ["get_property", "pause"], request_id)
        request_id += 1
        check(paused_after == paused, "快捷键总开关关闭后 Space 不改变播放状态")
        key("alt+d", 0.3)
        key("alt+d", 0.4)
        activate()
        click(x + w - 140, y + h - 31, 0.4)
        click(panel_x + 80, panel_y + int(95.5 + 6 * group_h), 0.2)
        click(panel_x + 638, panel_y + 140, 0.3)
        click(panel_x + 674, panel_y + 28, 0.2)

        time.sleep(1.0)
        _, x, y, w, h = activate()
        sh("xdotool", "mousemove", "--sync", str(x + w - 252), str(y + h - 31))
        time.sleep(0.6)
        counts = re.findall(r"字幕弹层 (\d+) 项", (OUT / "player.log").read_text(errors="replace"))
        item_count = int(counts[-1]) if counts else 0
        subtitle_height = 64 + 46 * item_count + 8
        subtitles = popup(320, subtitle_height)
        check(item_count >= 2 and subtitles is not None,
              f"字幕列表显示内嵌轨与可删除 NAS 字幕（{item_count} 项，{subtitle_height}px）")
        if subtitles:
            click(subtitles[0] + 292, subtitles[1] + 133, 1.0)
            deleted = mock_messages(9, 4)
            check(bool(deleted) and str(deleted[-1].get("path", "")).endswith("sub-chi.srt"),
                  "删除 NAS 字幕发送 9/4 且 path 正确")
            check(bool(mock_messages(12, 2)), "删除成功后自动刷新 12/2 字幕列表")
            inbound = []
            for line in (OUT / "mock.jsonl").read_text(errors="replace").splitlines():
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue
                message = entry.get("msg", {})
                if entry.get("dir") == "main->player" and message.get("f_type") == "12" and message.get("s_type") == "2":
                    inbound.append(message)
            check(bool(inbound) and all(not str(item.get("url", "")).endswith("sub-chi.srt")
                                       for item in inbound[-1].get("subtitleList", [])),
                  "刷新后的字幕列表已排除删除项")

        key("e", 0.4)
        episode = popup(320, 142)
        if episode is None:
            heights = []
            output = sh("xwininfo", "-root", "-children").stdout
            for line in output.splitlines():
                match = re.search(r"\s320x(\d+)\+(-?\d+)\+(-?\d+)\s+\+", line)
                if match and 100 <= int(match.group(1)) <= 360:
                    heights.append((int(match.group(1)), int(match.group(2)), int(match.group(3))))
            episode = (heights[0][1], heights[0][2]) if heights else None
        check(episode is not None, "E 打开选集列表")
        if episode:
            click(episode[0] + 118, episode[1] + 24, 0.3)
            click(episode[0] + 100, episode[1] + 72, 0.8)
            requests = mock_messages(3, 1)
            check(bool(requests) and requests[-1].get("info") == "/video/ep2.mkv",
                  "选集降序后首行仍发送原始第 2 集路径")
            key("e", 0.3)
            click(episode[0] + 261, episode[1] + 24, 0.4)
            skip = popup(320, 300)
            check(skip is not None, "选集页打开片头片尾设置")
            if skip:
                before_count = len(mock_messages(12, 0))
                click(skip[0] + 269, skip[1] + 135, 0.3)
                check(len(mock_messages(12, 0)) == before_count, "片头片尾调节不提前写 NAS")
                sh("import", "-window", "root", str(OUT / "skip-before-save.png"))
                click(skip[0] + 160, skip[1] + 281, 0.5)
                saved = mock_messages(12, 0)
                check(len(saved) == before_count + 1 and saved[-1].get("start") == 5,
                      "点击保存发送一次 12/0 且数值正确")

        log.flush()
        text = (OUT / "player.log").read_text(errors="replace")
        check("360° 投影不可用" not in text, "运行期间没有 360° 滤镜错误")
        mpv_log = Path("/tmp/zspace-mpv.log").read_text(errors="replace")
        check("[vf] [v360]" in mpv_log and "failed to configure the filter graph" not in mpv_log,
              "mpv 实际配置 v360 滤镜图且无硬件格式转换错误")
    finally:
        if PLAYER:
            PLAYER.terminate()
            try:
                PLAYER.wait(timeout=2)
            except subprocess.TimeoutExpired:
                PLAYER.kill()
                PLAYER.wait()
        if MOCK:
            MOCK.terminate()
            try:
                MOCK.wait(timeout=2)
            except subprocess.TimeoutExpired:
                MOCK.kill()
                MOCK.wait()
        cleanup_players()
        log.close()
    print(f"\n{PASS} 通过 / {FAIL} 失败；证据：{OUT}")
    return 1 if FAIL else 0


if __name__ == "__main__":
    raise SystemExit(main())
