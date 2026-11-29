#!/usr/bin/env python3
"""验证画质切换的「切换中 / 切换成功」两阶段卡片。"""
import json
import os
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MEDIA = ROOT / "selftest/media"
BIN = ROOT / "target/release/zspace-player"
PORT = 13932
OUT = Path("/tmp/zspace-quality-notice")
ENV = {**os.environ, "DISPLAY": os.environ.get("DISPLAY", ":0")}
PASS = FAIL = 0


def sh(*args, timeout=10):
    return subprocess.run(args, capture_output=True, text=True, env=ENV, timeout=timeout)


def check(name, ok, detail=""):
    global PASS, FAIL
    if ok:
        PASS += 1
        print(f"[PASS] {name}")
    else:
        FAIL += 1
        print(f"[FAIL] {name}" + (f" ({detail})" if detail else ""))


def wait_for(predicate, timeout, description):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.05)
    raise RuntimeError(f"等待超时: {description}")


def log_text():
    path = OUT / "player.log"
    return path.read_text(encoding="utf-8", errors="replace") if path.exists() else ""


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    for path in OUT.iterdir():
        if path.is_file():
            path.unlink()
    existing = sh("pgrep", "-x", "zspace-player").stdout.split()
    if existing:
        print("已有 zspace-player 在运行，先避免争用窗口: " + " ".join(existing))
        return 2
    if not (MEDIA / "multitrack.mkv").exists():
        print("缺测试样片，请先运行 run_selftest.sh")
        return 2

    mock = player = None
    try:
        mock_out = open(OUT / "mock.out", "w", encoding="utf-8")
        mock = subprocess.Popen(
            ["python3", str(ROOT / "selftest/mock_main.py"), "--media-dir", str(MEDIA),
             "--media", "multitrack.mkv", "--port", str(PORT), "--close-after", "30",
             "--quality-delay", "1.2", "--log", str(OUT / "mock.jsonl")],
            stdout=mock_out, stderr=subprocess.STDOUT, env=ENV,
        )
        wait_for(lambda: '"event": "ready"' in (OUT / "mock.out").read_text(errors="replace"),
                 5, "假主进程就绪")
        enc = urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": PORT}},
                                            separators=(",", ":")))
        with open(OUT / "player.log", "w", encoding="utf-8") as player_log:
            player = subprocess.Popen(
                [str(BIN), enc, "1", "1080,720", "zspace", "zh", "username=tester"],
                stdout=subprocess.DEVNULL, stderr=player_log, env=ENV,
            )
        wait_for(lambda: sh("xdotool", "search", "--class", "ZspacePlayer").stdout.strip(),
                 10, "播放器窗口")
        wid = sh("xdotool", "search", "--class", "ZspacePlayer").stdout.split()[0]
        sh("xdotool", "windowactivate", "--sync", wid)
        wait_for(lambda: "播放已开始" in log_text(), 12, "初始播放开始")
        wait_for(lambda: "收到码流列表 7/5: 3 项" in log_text(), 5, "码流列表")
        sh("xdotool", "windowraise", wid)
        sh("xdotool", "windowactivate", "--sync", wid)
        sh("xdotool", "windowfocus", wid)
        sh("xdotool", "key", "--window", wid, "y")

        wait_for(lambda: "提示卡片: 正在切换画质中" in log_text(), 2, "切换中提示")
        time.sleep(0.25)
        switching_log = log_text()
        sh("import", "-window", "root", str(OUT / "shot-switching.png"))
        check("选择画质后显示「正在切换画质中」", True)

        wait_for(lambda: "提示卡片: 切换成功，已切换到 360P" in log_text(), 5, "成功提示")
        time.sleep(0.2)
        success_log = log_text()
        sh("import", "-window", "root", str(OUT / "shot-success.png"))
        check("成功回包后显示「切换成功，已切换到 360P」", True)
        check("切换中提示先于成功提示",
              switching_log.index("提示卡片: 正在切换画质中")
              < success_log.index("提示卡片: 切换成功，已切换到 360P"))

        hides_at_success = success_log.count("提示卡片: 隐藏")
        wait_for(lambda: log_text().count("提示卡片: 隐藏") > hides_at_success, 5, "成功提示自动收起")
        check("成功提示 3 秒后自动收起", True)
        check("两阶段截图存在",
              (OUT / "shot-switching.png").stat().st_size > 0
              and (OUT / "shot-success.png").stat().st_size > 0)

        entries = [json.loads(line) for line in (OUT / "mock.jsonl").read_text().splitlines() if line.strip()]
        requests = [e["msg"] for e in entries if e.get("dir") == "player->main"
                    and e.get("msg", {}).get("f_type") == 7 and e["msg"].get("s_type") == 1]
        check("Y 键发送 7/1 且目标为高清", len(requests) == 1 and requests[0].get("result") == 1,
              f"requests={requests}")
        check("未向主进程请求 seek 新地址",
              not any(e.get("msg", {}).get("f_type") == 11 and e["msg"].get("s_type") == 1
                      for e in entries if e.get("dir") == "player->main"))
    except Exception as exc:  # noqa: BLE001
        check("画质提示交互流程", False, str(exc))
    finally:
        for proc in (player, mock):
            if proc is not None and proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)
        if "mock_out" in locals():
            mock_out.close()

    print(f"\n{PASS} 通过 / {FAIL} 失败")
    print(f"截图与日志: {OUT}")
    return 0 if FAIL == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
