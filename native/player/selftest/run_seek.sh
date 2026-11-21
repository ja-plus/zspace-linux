#!/usr/bin/env bash
# 进度/跳转手感自测：±10s 按钮是否瞬时、拖进度条是否跟手。
#
# 两个指标，都能从日志和消息流里数出来：
#   1. ±10s：点完立刻本地落位，**不发 11/1**（不发＝不用等主进程重新出地址，
#      也就没有重开媒体和重新缓冲的停顿）；
#   2. 拖动：手柄跟鼠标走，播放器只按 350ms 节流接收本地 seek，
#      松手才定稿——不会每个像素都去 flush 一次解码器。
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
OUT="$HERE/out-seek"
MEDIA="$HERE/media"
BIN="$ROOT/target/release/zspace-player"
PORT=${CONTROL_PORT:-13880}
export DISPLAY=${DISPLAY:-:0}

mkdir -p "$OUT"
rm -f "$OUT"/*.png "$OUT"/*.log "$OUT"/*.out "$OUT"/*.jsonl 2>/dev/null

PASS=0
FAIL=0
ok()  { PASS=$((PASS+1)); echo "[PASS] $1"; }
bad() { FAIL=$((FAIL+1)); echo "[FAIL] $1"; }

echo "== 0/4 构建 =="
(cd "$ROOT" && cargo build --release) || { echo "FAIL: 构建失败"; exit 1; }
[ -f "$MEDIA/multitrack.mkv" ] || { echo "缺样片（先跑 run_selftest.sh）"; exit 1; }

echo "== 1/4 起假主进程 + 播放器 =="
for pid in $(pgrep -x zspace-player 2>/dev/null); do kill "$pid" 2>/dev/null; done
sleep 0.3
python3 "$HERE/mock_main.py" --media-dir "$MEDIA" --media multitrack.mkv \
  --port "$PORT" --close-after 120 --log "$OUT/mock.jsonl" \
  > "$OUT/mock.out" 2>&1 &
MOCK_PID=$!
trap 'kill $MOCK_PID 2>/dev/null; for pid in $(pgrep -x zspace-player 2>/dev/null); do kill $pid 2>/dev/null; done' EXIT
for _ in $(seq 1 50); do
  grep -q '"event": "ready"' "$OUT/mock.out" 2>/dev/null && break
  sleep 0.1
done
ENC=$(python3 - <<PY
import json, urllib.parse
print(urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": $PORT}}, separators=(",", ":"))))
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
[ -z "$WID" ] && { echo "FAIL: 窗口没起来"; exit 1; }
sleep 3
read -r WX WY WW WH < <(xdotool getwindowgeometry --shell "$WID" 2>/dev/null |
  awk -F= '/^X=/{x=$2} /^Y=/{y=$2} /^WIDTH=/{w=$2} /^HEIGHT=/{h=$2} END{print x, y, w, h}')
echo "window=($WX,$WY ${WW}x${WH})"
# 先激活播放器并抖一下鼠标：控制栏只在聚焦时显示
xdotool windowactivate --sync "$WID" 2>/dev/null
xdotool mousemove --sync $((WX + WW / 2)) $((WY + WH / 2)) 2>/dev/null; sleep 0.15
xdotool click 1 2>/dev/null; sleep 0.4
xdotool mousemove --sync $((WX + WW / 2)) $((WY + WH / 2)) 2>/dev/null; sleep 0.15
xdotool mousemove --sync $((WX + WW / 2 + 20)) $((WY + WH / 2)) 2>/dev/null; sleep 0.5
# 控制栏按钮：起点 x=8、每个按钮位 56 → 快退中心 8+56+28=92、快进 8+112+48=... 见下
BAR_Y=$((WY + WH - 31))
# 进度条画在控制栏顶部（栏内 y=5，命中带 0..15），拖拽要点这里；
# 点按钮行的 y 会命中快进按钮（自测第一版就撞到，实际拖到的是 +30s）
SEEK_Y=$((WY + WH - 66 + 8))
REWIND_X=$((WX + 92))
FORWARD_X=$((WX + 148))
# 进度条：左右边距 24
seek_x () { python3 -c "print(int(24 + $1 * ($WW - 48)))"; }

echo "== 2/4 ±10s：本地落位、不发 11/1 =="
BEFORE=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
xdotool mousemove "$REWIND_X" "$BAR_Y" 2>/dev/null; sleep 0.1
xdotool click 1 2>/dev/null
sleep 0.9
AFTER=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
if [ "$AFTER" -gt "$BEFORE" ]; then
  ok "点快退立刻触发本地 seek（新增 $((AFTER-BEFORE)) 条）"
else
  bad "点快退没有触发 seek"
fi
if grep -aq "seek → .*（本地" "$OUT/player.log"; then
  ok "走的是本地 seek（libvlc 直接跳）"
else
  bad "没有走本地 seek"
fi
if grep -aq "发送 11/1" "$OUT/player.log"; then
  bad "仍然向主进程要新地址（会卡顿）"
else
  ok "没有发 11/1，不用重开媒体"
fi
# 位置真的动了：日志里跳前位置和目标要对得上
if grep -aqE "seek → [0-9.]+s（本地，跳前 [0-9.]+s）" "$OUT/player.log"; then
  ok "日志记录了跳转前后位置"
else
  bad "日志没有前后位置"
fi

echo "== 3/4 快进 +30s =="
xdotool mousemove "$FORWARD_X" "$BAR_Y" 2>/dev/null; sleep 0.1
xdotool click 1 2>/dev/null
sleep 0.9
if grep -aq "发送 11/1" "$OUT/player.log"; then
  bad "快进仍然走 11/1"
else
  ok "快进同样本地落位"
fi

echo "== 4/4 拖进度条：跟手 + 节流 =="
BEFORE=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
X0=$(seek_x 0.10); Y=$SEEK_Y
X1=$(seek_x 0.75)
xdotool mousemove $((WX + X0)) "$Y" 2>/dev/null; sleep 0.1
xdotool mousedown 1 2>/dev/null; sleep 0.15
# 分 12 步拖到 75%，模拟真人拖拽（每步 ~40ms）
for i in $(seq 1 12); do
  X=$(( WX + X0 + (X1 - X0) * i / 12 ))
  xdotool mousemove "$X" "$Y" 2>/dev/null
  sleep 0.04
  if [ "$i" -eq 9 ]; then
    # 拖到 60% 左右时截一张，手柄应当在指针位置附近
    import -window root "$OUT/shot-dragging.png" 2>/dev/null
  fi
done
sleep 0.2
xdotool mouseup 1 2>/dev/null
sleep 0.9
AFTER=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
ADDS=$((AFTER-BEFORE))
echo "拖动期间 & 松手共下发 $ADDS 次 seek（12 步拖动 + 1 次定稿）"
# 350ms 节流：一次 ~0.6s 的拖动 + 定稿，正常在 3 次以内
if [ "$ADDS" -le 4 ] && [ "$ADDS" -ge 1 ]; then
  ok "拖动有节流（$ADDS 次，不是每个像素一次）"
else
  bad "拖动 seek 次数异常（$ADDS 次）"
fi
FINAL=$(grep -a "seek → " "$OUT/player.log" | tail -1 | sed -E 's/.*seek → ([0-9.]+)s.*/\1/')
WANT=$(python3 -c "print(round(45 * 0.75, 1))")
echo "松手落点 $FINAL s（期望约 ${WANT}s）"
if python3 -c "import sys; sys.exit(0 if abs(float('$FINAL') - $WANT) <= 2.5 else 1)"; then
  ok "松手落点与指针位置一致"
else
  bad "松手落点与指针位置不符"
fi
if grep -aq "发送 11/1" "$OUT/player.log"; then
  bad "拖动过程发了 11/1"
else
  ok "整段拖动都没有 11/1"
fi

echo
echo "截图：$OUT"
echo "$PASS 通过 / $FAIL 失败"
[ "$FAIL" -eq 0 ] && echo "SEEK VERIFY PASS" || echo "SEEK VERIFY FAIL"
kill "$PLAYER_PID" 2>/dev/null; kill "$MOCK_PID" 2>/dev/null
[ "$FAIL" -eq 0 ]
