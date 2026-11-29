#!/usr/bin/env bash
# 端到端自测：假主进程 + /splay HTTP 样片 + 窗口播放 + 键盘控制 + 截图证据。
# 依赖：ffmpeg、xdotool、xwininfo、ImageMagick(import/convert/identify)、python3。
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
OUT="$HERE/out"
MEDIA="$HERE/media"
BIN="$ROOT/target/release/zspace-player"
CONTROL_PORT=${CONTROL_PORT:-13800}
export DISPLAY=${DISPLAY:-:0}

cleanup_players() {
  for pid in $(pgrep -x zspace-player 2>/dev/null); do kill "$pid" 2>/dev/null; done
  for pid in $(pgrep -f "^$ROOT/target/release/mpv/bin/mpv --idle=yes" 2>/dev/null); do
    kill "$pid" 2>/dev/null
  done
}

mkdir -p "$OUT" "$MEDIA"
rm -f "$OUT"/*.jsonl "$OUT"/*.log "$OUT"/*.out "$OUT"/*.png "$OUT"/*.txt

# 播放器把音轨/字幕选择写到 $XDG_CONFIG_HOME/zspace/track-preferences.json，
# 重启同一部片时会恢复。自测必须从「首次播放」开始（12/2、9/3 的自动字幕索引
# 才会落地），否则本机历史选择会让这几项判据永远失败；也避免改到用户真实配置。
export XDG_CONFIG_HOME="$OUT/config"
rm -rf "$XDG_CONFIG_HOME"
mkdir -p "$XDG_CONFIG_HOME"

echo "== 1/8 构建 =="
(cd "$ROOT" && cargo build --release) || { echo "FAIL: 构建失败"; exit 1; }

echo "== 2/8 生成样片 =="
if [ ! -f "$MEDIA/multitrack.mkv" ]; then
  printf '1\n00:00:00,500 --> 00:00:04,000\nEnglish subtitle line one\n\n2\n00:00:05,000 --> 00:00:09,000\nEnglish subtitle line two\n\n' > "$MEDIA/sub1.srt"
  printf '1\n00:00:00,500 --> 00:00:04,000\n中文字幕一号\n\n2\n00:00:05,000 --> 00:00:09,000\n中文字幕二号\n\n' > "$MEDIA/sub2.srt"
  ffmpeg -nostdin -hide_banner -loglevel error -y \
    -f lavfi -i testsrc2=size=960x540:rate=25:duration=45 \
    -f lavfi -i sine=frequency=440:duration=45 \
    -f lavfi -i sine=frequency=880:duration=45 \
    -i "$MEDIA/sub1.srt" -i "$MEDIA/sub2.srt" \
    -map 0:v -map 1:a -map 2:a -map 3:s -map 4:s \
    -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac -b:a 96k -c:s srt \
    -metadata:s:a:0 language=eng -metadata:s:a:1 language=chi \
    -metadata:s:s:0 language=eng -metadata:s:s:1 language=chi \
    "$MEDIA/multitrack.mkv" || { echo "FAIL: 样片生成失败"; exit 1; }
fi

# 外挂字幕样片（12/2 与 10/1 用）
printf '1\n00:00:00,000 --> 00:00:20,000\n外挂字幕（12/2）\n\n' > "$MEDIA/sub-chi.srt"
printf '1\n00:00:00,000 --> 00:00:20,000\n本地字幕（10/1）\n\n' > "$MEDIA/sub-local.srt"
printf '1\n00:00:00,000 --> 00:00:20,000\n在线字幕（9/3）\n\n' > "$MEDIA/sub-search.srt"

echo "== 3/8 清理残留实例 =="
cleanup_players
for pid in $(pgrep -f "mock_main.py --media-dir $MEDIA" 2>/dev/null); do
  case "$pid" in "$$") ;; *) kill "$pid" 2>/dev/null ;; esac
done
sleep 0.3

echo "== 4/8 启动假主进程 =="
python3 "$HERE/mock_main.py" --media-dir "$MEDIA" --media multitrack.mkv \
  --port "$CONTROL_PORT" --close-after "${CLOSE_AFTER:-36}" --skip-start 10 --skip-end 35 \
  --log "$OUT/mock.jsonl" \
  > "$OUT/mock.out" 2>&1 &
MOCK_PID=$!
trap 'kill $MOCK_PID 2>/dev/null; cleanup_players' EXIT

for _ in $(seq 1 50); do
  grep -q '"event": "ready"' "$OUT/mock.out" 2>/dev/null && break
  sleep 0.1
done
if ! grep -q '"event": "ready"' "$OUT/mock.out" 2>/dev/null; then
  echo "FAIL: 假主进程未就绪"; cat "$OUT/mock.out"; exit 1
fi
HTTP_PORT=$(python3 -c "import json;print(json.load(open('$OUT/mock.out'))['http_port'])" 2>/dev/null || true)
echo "control=$CONTROL_PORT http=$HTTP_PORT"

echo "== 5/8 启动播放器 =="
ENC=$(python3 - <<PY
import json, urllib.parse
print(urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": $CONTROL_PORT}}, separators=(",", ":"))))
PY
)
"$BIN" "$ENC" "1" "1080,720" "zspace" zh "username=tester" \
  > "$OUT/player.out" 2> "$OUT/player.log" &
PLAYER_PID=$!

WID=""
for _ in $(seq 1 100); do
  WID=$(xdotool search --class ZspacePlayer 2>/dev/null | head -1)
  [ -n "$WID" ] && break
  sleep 0.1
done
if [ -z "$WID" ]; then
  echo "FAIL: 未找到播放器窗口"; grep -a "\[player\]" "$OUT/player.out" | tail -20; exit 1
fi
echo "window=$WID"

# mpv 后端（HDR/杜比模式）首帧比 VLC 慢：gpu-next 初始化 + 首帧着色器编译。
# 判据不变，只是给它多一点时间（VLC 仍然是 4 秒）。
sleep "${FIRST_FRAME_WAIT:-4}"
import -window root "$OUT/shot-window.png" 2>/dev/null
xwininfo -id "$WID" > "$OUT/window-info.txt" 2>&1

# 键盘控制：
#   n = 下一集（3/1 → 3/2）
#   a = 切音轨（6/1 → 6/3 新地址）
#   s = 切字幕（11/2）
#   l = 本地字幕（10/1）
#   y = 下一个码流（7/1 → 7/3）
#   ] = 倍速、f = 全屏
xdotool key --window "$WID" n 2>/dev/null; sleep 4.0
xdotool key --window "$WID" a 2>/dev/null; sleep 1.2
xdotool key --window "$WID" s 2>/dev/null; sleep 0.8
xdotool key --window "$WID" l 2>/dev/null; sleep 1.2
xdotool key --window "$WID" y 2>/dev/null; sleep 1.2
python3 - "$PLAYER_PID" "$WID" "$OUT/rate.json" <<'PY'
import json
import pathlib
import socket
import subprocess
import sys
import time

player_pid, window_id, output = sys.argv[1:]
sock_path = next(pathlib.Path("/tmp").glob(f"zspace-mpv-{player_pid}-*.sock"), None)
result = {"backend": "mpv" if sock_path else "vlc"}
if sock_path:
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(2)
    sock.connect(str(sock_path))
    stream = sock.makefile("rwb", buffering=0)
    request_id = 0

    def query(command):
        global request_id
        request_id += 1
        stream.write((json.dumps({"command": command, "request_id": request_id}) + "\n").encode())
        while True:
            response = json.loads(stream.readline())
            if response.get("request_id") == request_id:
                if response.get("error") != "success":
                    raise RuntimeError(response)
                return response.get("data")

    before = query(["get_property", "speed"])
    start_pos = query(["get_property", "time-pos"])
    started = time.monotonic()
    subprocess.run(["xdotool", "key", "--window", window_id, "bracketright"], check=True)
    deadline = time.monotonic() + 2
    after = before
    while time.monotonic() < deadline:
        time.sleep(0.05)
        after = query(["get_property", "speed"])
        if abs(after - 1.25) < 0.01:
            break
    time.sleep(0.8)
    end_pos = query(["get_property", "time-pos"])
    elapsed = time.monotonic() - started
    result.update({
        "before": before,
        "after": after,
        "advance": end_pos - start_pos,
        "wall": elapsed,
    })
    sock.close()
else:
    subprocess.run(["xdotool", "key", "--window", window_id, "bracketright"], check=True)
    time.sleep(0.4)
pathlib.Path(output).write_text(json.dumps(result), encoding="utf-8")
PY
xdotool key --window "$WID" f 2>/dev/null; sleep 1.8
import -window root "$OUT/shot-fullscreen.png" 2>/dev/null
xwininfo -id "$WID" > "$OUT/window-info-fullscreen.txt" 2>&1

# 暂停/继续 + seek（11/1 → 11/3 新地址）
xdotool key --window "$WID" space 2>/dev/null; sleep 1.0
xdotool key --window "$WID" space 2>/dev/null; sleep 0.6
xdotool key --window "$WID" Right 2>/dev/null; sleep 3.0

# 等播放器自己退出（mock 在 26s 后下发 f_type=0）
for _ in $(seq 1 400); do
  kill -0 "$PLAYER_PID" 2>/dev/null || break
  sleep 0.1
done
if kill -0 "$PLAYER_PID" 2>/dev/null; then
  echo "WARN: 播放器未在预期时间内退出，强制结束"
  kill "$PLAYER_PID" 2>/dev/null
fi
wait "$PLAYER_PID" 2>/dev/null
PLAYER_RC=$?
echo "player_rc=$PLAYER_RC"

# 等 mock 收尾
for _ in $(seq 1 30); do
  kill -0 "$MOCK_PID" 2>/dev/null || break
  sleep 0.1
done
kill "$MOCK_PID" 2>/dev/null
sleep 0.2

echo "== 6/8 覆盖层：结束页 =="
# 一个播放器实例单独跑：不靠 f_type=0 结束，而是让 45s 样片自然播完，
# 检查结束页是否弹出（日志 + 截图）。
overlay_case () {
  local name=$1 extra=$2 wait_s=$3 shot=$4
  local port=$((CONTROL_PORT + 2))
  cleanup_players
  sleep 0.3
  # shellcheck disable=SC2086
  python3 "$HERE/mock_main.py" --media-dir "$MEDIA" --media multitrack.mkv \
    --port "$port" --close-after 90 $extra --log "$OUT/mock-$name.jsonl" \
    > "$OUT/mock-$name.out" 2>&1 &
  local mp=$!
  for _ in $(seq 1 50); do grep -q '"event": "ready"' "$OUT/mock-$name.out" 2>/dev/null && break; sleep 0.1; done
  local enc
  enc=$(python3 -c "import json,urllib.parse;print(urllib.parse.quote(json.dumps({'server':{'ip':'127.0.0.1','port':$port}},separators=(',',':'))))")
  "$BIN" "$enc" "1" "1080,720" "zspace" zh "username=tester" \
    > "$OUT/$name.out" 2> "$OUT/$name-player.log" &
  local pp=$!
  local wid=""
  for _ in $(seq 1 100); do wid=$(xdotool search --class ZspacePlayer 2>/dev/null | head -1); [ -n "$wid" ] && break; sleep 0.1; done
  [ -n "$wid" ] && xdotool windowraise "$wid" 2>/dev/null
  # 覆盖层只在播放器是活动窗口时映射（失焦就收起，免得盖住别的应用）。
  # 从 IDE/终端里跑自测时焦点会被抢走，等待期间持续把播放器抬回前台。
  for _ in $(seq 1 $((wait_s * 2))); do
    [ -n "$wid" ] && xdotool windowactivate "$wid" 2>/dev/null
    sleep 0.5
  done
  xdotool mousemove 640 400 2>/dev/null
  import -window root "$OUT/$shot" 2>/dev/null
  kill "$pp" 2>/dev/null; kill "$mp" 2>/dev/null
  sleep 0.4
}
overlay_case end "" "${END_WAIT:-48}" shot-end.png
echo "== 7/8 覆盖层：错误页 =="
overlay_case error "--error-after 5" 8 shot-error.png

echo "== 8/8 校验 =="
python3 "$HERE/check_result.py" --out "$OUT" --rc "$PLAYER_RC" | tee "$OUT/summary.txt"
RESULT=${PIPESTATUS[0]}
if [ $RESULT -eq 0 ]; then
  echo "SELFTEST PASS"
else
  echo "SELFTEST FAIL"
fi
exit $RESULT
