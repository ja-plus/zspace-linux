#!/usr/bin/env bash
# 连播/循环自测：播完一集之后到底停不停、下一集是谁。
#
# 覆盖三种官方行为（都在设置面板里选）：
#   1. 定时播放 → 按集数「播放2集」：第 1 集播完自动切第 2 集，第 2 集播完停；
#   2. 循环播放 → 「单视频循环」：播完原地重播，不动剧集；
#   3. 循环播放 → 「全部循环」：播到列表末尾回到第 1 集。
#
# 样片用 12 秒短片，让"播完"这件事在几十秒内发生；用 mock.jsonl 的 3/1 上行
# 和 player.log 两侧取证。
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
OUT="$HERE/out-continuity"
MEDIA="$HERE/media"
BIN="$ROOT/target/release/zspace-player"
PORT=${CONTROL_PORT:-13870}
export DISPLAY=${DISPLAY:-:0}

mkdir -p "$OUT" "$MEDIA"
rm -f "$OUT"/*.png "$OUT"/*.log "$OUT"/*.out "$OUT"/*.jsonl 2>/dev/null

PASS=0
FAIL=0
ok()  { PASS=$((PASS+1)); echo "[PASS] $1"; }
bad() { FAIL=$((FAIL+1)); echo "[FAIL] $1"; }
cleanup_players() {
  for pid in $(pgrep -x zspace-player 2>/dev/null); do kill "$pid" 2>/dev/null; done
  for pid in $(pgrep -f "^$ROOT/target/release/mpv/bin/mpv --idle=yes" 2>/dev/null); do
    kill "$pid" 2>/dev/null
  done
}
trap 'kill ${MOCK_PID:-} 2>/dev/null; cleanup_players' EXIT

echo "== 0/4 构建 =="
(cd "$ROOT" && cargo build --release) || { echo "FAIL: 构建失败"; exit 1; }

echo "== 1/4 生成 12 秒样片 =="
for f in short1 ep2; do
  if [ ! -f "$MEDIA/$f.mkv" ]; then
    ffmpeg -nostdin -hide_banner -loglevel error -y \
      -f lavfi -i "testsrc2=size=640x360:rate=25:duration=12" \
      -f lavfi -i "sine=frequency=$([ "$f" = short1 ] && echo 440 || echo 660):duration=12" \
      -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac -b:a 64k \
      "$MEDIA/$f.mkv" || { echo "FAIL: 样片生成失败 $f"; exit 1; }
  fi
done

cleanup_players
sleep 0.3

# 起一轮：给定 mock 的 media，返回后由调用方等待断言
start_round () {
  local media=$1 port=$2 tag=$3
  python3 "$HERE/mock_main.py" --media-dir "$MEDIA" --media "$media" \
    --port "$port" --close-after 120 --log "$OUT/mock-$tag.jsonl" \
    > "$OUT/mock-$tag.out" 2>&1 &
  MOCK_PID=$!
  for _ in $(seq 1 50); do
    grep -q '"event": "ready"' "$OUT/mock-$tag.out" 2>/dev/null && break
    sleep 0.1
  done
  local enc
  enc=$(python3 - <<PY
import json, urllib.parse
print(urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": $port}}, separators=(",", ":"))))
PY
)
  "$BIN" "$enc" "1" "1080,720" "zspace" zh "username=tester" \
    > "$OUT/player-$tag.out" 2> "$OUT/player-$tag.log" &
  PLAYER_PID=$!
  WID=""
  for _ in $(seq 1 100); do
    WID=$(xdotool search --class ZspacePlayer 2>/dev/null | head -1)
    [ -n "$WID" ] && break
    sleep 0.1
  done
  [ -z "$WID" ] && { echo "FAIL: 窗口没起来"; return 1; }
  sleep 1.5
  read -r WX WY WW WH < <(xdotool getwindowgeometry --shell "$WID" 2>/dev/null |
    awk -F= '/^X=/{x=$2} /^Y=/{y=$2} /^WIDTH=/{w=$2} /^HEIGHT=/{h=$2} END{print x, y, w, h}')
  GEAR_X=$((WX + WW - 140)); GEAR_Y=$((WY + WH - 31))
  PX=$((WX + (WW - 720) / 2)); PY=$((WY + (WH - 490) / 2))
  GROUP_Y=(95 128 161 194 226 259 292 325 357 390 423)
}

click () { xdotool mousemove "$1" "$2" 2>/dev/null; sleep 0.12; xdotool click 1 2>/dev/null; sleep "${3:-0.4}"; }
wait_log () { # 正则 秒数
  for _ in $(seq 1 $(( $2 * 4 ))); do
    grep -aqE "$1" "$CUR_LOG" && return 0
    sleep 0.25
  done
  return 1
}

echo "== 2/4 按集数播放 2 集 =="
start_round short1.mkv "$PORT" ep-count || exit 1
CUR_LOG="$OUT/player-ep-count.log"
CUR_MOCK="$OUT/mock-ep-count.jsonl"
click "$GEAR_X" "$GEAR_Y" 0.7
# 左栏第 9 项「定时播放」→ 右栏「播放2集」（第 2 格）
click $((PX + 80)) $((PY + GROUP_Y[8])) 0.5
click $((PX + 467)) $((PY + 186)) 0.6
grep -aq "连播：本段共播 2 集后停" "$CUR_LOG" && ok "「播放2集」写入设置" || bad "「播放2集」没有写进设置"

if wait_log "连播：已播 1 集，切下一集" 25; then
  ok "第 1 集播完自动切下一集"
else
  bad "第 1 集播完没有自动切集"
fi
# 3/1 上行应当指向第 2 集
if grep -aq "ep2.mkv" "$CUR_MOCK" 2>/dev/null; then
  ok "上行 3/1 指向第 2 集 (/video/ep2.mkv)"
else
  bad "没有 3/1 切集上行"
fi
if wait_log "连播已停：本段播完 2 集|覆盖层: 结束页" 30; then
  ok "第 2 集播完后按策略停下（不再切第 3 集）"
else
  bad "第 2 集播完没有停下"
fi
kill "$PLAYER_PID" 2>/dev/null; kill "$MOCK_PID" 2>/dev/null; sleep 0.6

echo "== 3/4 单视频循环：播完原地重播 =="
start_round short1.mkv "$((PORT + 2))" single-loop || exit 1
CUR_LOG="$OUT/player-single-loop.log"
CUR_MOCK="$OUT/mock-single-loop.jsonl"
click "$GEAR_X" "$GEAR_Y" 0.7
# 左栏第 8 项「循环播放」→「单视频循环」第 2 行
click $((PX + 80)) $((PY + GROUP_Y[7])) 0.5
click $((PX + 400)) $((PY + 230)) 0.6
grep -aq "循环播放：单视频循环" "$CUR_LOG" && ok "「单视频循环」写入设置" || bad "「单视频循环」没有写进设置"
if wait_log "循环播放：单视频循环，回到开头" 25; then
  ok "播完原地重播（不走 3/1）"
else
  bad "单视频循环没有重播"
fi
if grep -aq "\"f_type\": 3" "$CUR_MOCK" 2>/dev/null; then
  bad "单视频循环不该发 3/1 切集"
else
  ok "单视频循环没有误发 3/1"
fi
kill "$PLAYER_PID" 2>/dev/null; kill "$MOCK_PID" 2>/dev/null; sleep 0.6

echo "== 4/4 全部循环：播到末尾回第 1 集 =="
start_round short1.mkv "$((PORT + 4))" all-loop || exit 1
CUR_LOG="$OUT/player-all-loop.log"
CUR_MOCK="$OUT/mock-all-loop.jsonl"
click "$GEAR_X" "$GEAR_Y" 0.7
click $((PX + 80)) $((PY + GROUP_Y[7])) 0.5
# 「全部循环」是第 3 行：顺序 1 行 63、单视频 1 行 63 → 第三行 y≈281
click $((PX + 400)) $((PY + 290)) 0.6
grep -aq "循环播放：全部循环" "$CUR_LOG" && ok "「全部循环」写入设置" || bad "「全部循环」没有写进设置"
if wait_log "全部循环：回到第 1 集" 35; then
  ok "第 2 集播完回到第 1 集"
else
  bad "全部循环没有回到第 1 集"
fi
kill "$PLAYER_PID" 2>/dev/null; kill "$MOCK_PID" 2>/dev/null

echo
echo "证据：$OUT"
echo "$PASS 通过 / $FAIL 失败"
[ "$FAIL" -eq 0 ] && echo "CONTINUITY PASS" || echo "CONTINUITY FAIL"
[ "$FAIL" -eq 0 ]
