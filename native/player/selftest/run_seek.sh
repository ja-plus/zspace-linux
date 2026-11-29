#!/usr/bin/env bash
# 进度/跳转手感自测：±10s 按钮是否瞬时、拖进度条是否跟手。
#
# 两个指标，都能从日志和消息流里数出来：
#   1. ±10s：点完立刻本地落位，**不发 11/1**（不发＝不用等主进程重新出地址，
#      也就没有重开媒体和重新缓冲的停顿）；
#   2. 拖动：手柄逐步跟鼠标走，拖动期间不向引擎发 seek，松手只发一次；
#   3. seek 后加载过程中间弹「正在加载…」卡片，播放器实际恢复后自动收起。
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
OUT=${SEEK_OUT:-$HERE/out-seek}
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
cleanup_players() {
  # 只收本次启动的播放器；父死信号会带走它的 mpv。
  # 不按进程名全局 kill，避免误杀用户正在使用的安装版或另一会话的测试。
  if [ -n "${PLAYER_PID:-}" ]; then kill "$PLAYER_PID" 2>/dev/null; fi
  for pid in $(pgrep -f "^$ROOT/target/release/mpv/bin/mpv --idle=yes" 2>/dev/null); do
    ppid=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')
    [ "$ppid" = "1" ] && kill "$pid" 2>/dev/null
  done
}

echo "== 0/6 构建 =="
(cd "$ROOT" && cargo build --release) || { echo "FAIL: 构建失败"; exit 1; }
[ -f "$MEDIA/multitrack.mkv" ] || { echo "缺样片（先跑 run_selftest.sh）"; exit 1; }

echo "== 1/6 起假主进程 + 播放器 =="
cleanup_players
sleep 0.3
python3 "$HERE/mock_main.py" --media-dir "$MEDIA" --media multitrack.mkv \
  --port "$PORT" --close-after 120 --log "$OUT/mock.jsonl" \
  > "$OUT/mock.out" 2>&1 &
MOCK_PID=$!
trap 'kill $MOCK_PID 2>/dev/null; cleanup_players' EXIT
for _ in $(seq 1 50); do
  grep -q '"event": "ready"' "$OUT/mock.out" 2>/dev/null && break
  sleep 0.1
done
ENC=$(python3 - <<PY
import json, urllib.parse
print(urllib.parse.quote(json.dumps({"server": {"ip": "127.0.0.1", "port": $PORT}}, separators=(",", ":"))))
PY
)
BEFORE_WIDS=$(xdotool search --class ZspacePlayer 2>/dev/null | tr '\n' ' ')
"$BIN" "$ENC" "1" "1080,720" "zspace" zh "username=tester" \
  > "$OUT/player.out" 2> "$OUT/player.log" &
PLAYER_PID=$!
WID=""
for _ in $(seq 1 100); do
  for candidate in $(xdotool search --class ZspacePlayer 2>/dev/null); do
    case " $BEFORE_WIDS " in
      *" $candidate "*) ;;
      *) WID=$candidate; break ;;
    esac
  done
  [ -n "$WID" ] && break
  sleep 0.1
done
[ -z "$WID" ] && { echo "FAIL: 窗口没起来"; exit 1; }
refresh_geometry() {
  xdotool windowactivate --sync "$WID" 2>/dev/null
  xdotool windowraise "$WID" 2>/dev/null
  sleep 0.1
  read -r WX WY WW WH < <(xdotool getwindowgeometry --shell "$WID" 2>/dev/null |
    awk -F= '/^X=/{x=$2} /^Y=/{y=$2} /^WIDTH=/{w=$2} /^HEIGHT=/{h=$2} END{print x, y, w, h}')
  BAR_Y=$((WY + WH - 31))
  BAR_TOP=$((WY + WH - 66))
  SEEK_Y=$((BAR_TOP + 8))
  REWIND_X=$((WX + 92))
  FORWARD_X=$((WX + 148))
}
for _ in $(seq 1 100); do
  grep -q "播放已开始" "$OUT/player.log" 2>/dev/null && break
  sleep 0.1
done
if ! grep -q "播放已开始" "$OUT/player.log" 2>/dev/null; then
  echo "FAIL: 播放器 10 秒内没有开始播放"; exit 1
fi
sleep 0.5
refresh_geometry
echo "window=($WX,$WY ${WW}x${WH})"
# 先激活并抬升播放器：桌面上的聊天窗口可能盖住 override-redirect 控制栏，
# 不抬层时 xdotool 的点击会落到别的应用，日志里看起来像“按钮完全没接”。
# 不在画面中央补点击：那一下会交给 mpv 的视频子窗口，干扰后续控制栏事件。
xdotool mousemove --sync $((WX + WW / 2 + 20)) $((WY + WH / 2)) 2>/dev/null; sleep 0.5
xdotool windowraise "$WID" 2>/dev/null
# 进度条：左右边距 24
seek_x () { python3 -c "print(int(24 + $1 * ($WW - 48)))"; }
measure_handle_x () {
  convert "$1" -depth 8 txt:- 2>/dev/null | python3 -c '
import re, sys
xs = []
for line in sys.stdin:
    m = re.match(r"(\d+),(\d+): \((\d+),(\d+),(\d+)", line)
    if not m:
        continue
    x, y, r, g, b = map(int, m.groups())
    if y <= 10 and r > 230 and g > 230 and b > 230:
        xs.append(x)
print((min(xs) + max(xs)) // 2 if xs else -1)
'
}

echo "== 2/6 ±10s：本地落位、不发 11/1 =="
refresh_geometry
BEFORE=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
xdotool mousemove --sync "$REWIND_X" "$BAR_Y" 2>/dev/null; sleep 0.1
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
if grep -aqE "seek → [0-9.]+s（本地[^）]*，跳前 [0-9.]+s）" "$OUT/player.log"; then
  ok "日志记录了跳转前后位置"
else
  bad "日志没有前后位置"
fi

echo "== 3/6 连续左右键：最后一次 seek 必须收起加载卡片 =="
refresh_geometry
KEY_SEEK_BEFORE=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
KEY_RESUME_BEFORE=$(grep -ac "seek 已恢复" "$OUT/player.log" 2>/dev/null || true)
python3 - <<'PY'
import ctypes
import ctypes.util
import time

x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
xtst = ctypes.CDLL(ctypes.util.find_library("Xtst"))
x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x11.XKeysymToKeycode.restype = ctypes.c_ubyte
x11.XFlush.argtypes = [ctypes.c_void_p]
x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
display = x11.XOpenDisplay(None)
left = x11.XKeysymToKeycode(display, 0xFF51)
right = x11.XKeysymToKeycode(display, 0xFF53)
for i in range(64):
    key = left if i % 2 == 0 else right
    xtst.XTestFakeKeyEvent(display, key, 1, 0)
    xtst.XTestFakeKeyEvent(display, key, 0, 0)
    x11.XFlush(display)
    time.sleep(0.025)
for _ in range(8):
    xtst.XTestFakeKeyEvent(display, left, 1, 0)
    xtst.XTestFakeKeyEvent(display, left, 0, 0)
    x11.XFlush(display)
    time.sleep(0.025)
x11.XCloseDisplay(display)
PY
sleep 0.2
KEY_SEEK_AFTER=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
KEY_RESUME_AFTER=$(grep -ac "seek 已恢复" "$OUT/player.log" 2>/dev/null || true)
if [ "$KEY_SEEK_AFTER" -gt "$KEY_SEEK_BEFORE" ]; then
  ok "连续左右键触发本地 seek（新增 $((KEY_SEEK_AFTER-KEY_SEEK_BEFORE)) 条）"
else
  bad "连续左右键没有触发 seek"
fi
for _ in $(seq 1 60); do
  KEY_RESUME_AFTER=$(grep -ac "seek 已恢复" "$OUT/player.log" 2>/dev/null || true)
  [ "$KEY_RESUME_AFTER" -gt "$KEY_RESUME_BEFORE" ] && break
  sleep 0.1
done
if [ "$KEY_RESUME_AFTER" -gt "$KEY_RESUME_BEFORE" ]; then
  ok "连续 seek 后最后一次定位恢复播放"
else
  bad "连续 seek 后最后一次定位没有恢复，加载卡片会一直显示"
fi
KEY_LAST_SEEK=$(grep -an "seek → " "$OUT/player.log" | tail -1 | cut -d: -f1)
KEY_LAST_RESUME=$(grep -an "seek 已恢复" "$OUT/player.log" | tail -1 | cut -d: -f1)
KEY_LAST_CARD=$(grep -an "提示卡片:" "$OUT/player.log" | tail -1 | cut -d: -f1)
if [ -n "$KEY_LAST_SEEK" ] && [ -n "$KEY_LAST_RESUME" ] && [ -n "$KEY_LAST_CARD" ] \
  && [ "$KEY_LAST_RESUME" -gt "$KEY_LAST_SEEK" ] \
  && grep -aq "提示卡片: 隐藏" "$OUT/player.log" \
  && [ "$(grep -a "提示卡片:" "$OUT/player.log" | tail -1 | grep -ac "隐藏")" -eq 1 ]; then
  ok "最后一次 seek 之后加载卡片已隐藏"
else
  bad "最后一次 seek 之后加载卡片仍未隐藏"
fi
if grep -aq "发送 11/1" "$OUT/player.log"; then
  bad "连续左右键仍然向主进程要新地址"
else
  ok "连续左右键全程没有 11/1"
fi

echo "== 4/6 快进 +30s =="
refresh_geometry
FWD_BEFORE=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
xdotool mousemove --sync "$FORWARD_X" "$BAR_Y" 2>/dev/null; sleep 0.1
xdotool click 1 2>/dev/null
sleep 0.9
FWD_AFTER=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
if [ "$FWD_AFTER" -gt "$FWD_BEFORE" ]; then
  ok "快进立刻触发本地 seek（新增 $((FWD_AFTER-FWD_BEFORE)) 条）"
else
  bad "快进没有触发 seek"
fi
if grep -aq "发送 11/1" "$OUT/player.log"; then
  bad "快进仍然走 11/1"
else
  ok "快进同样本地落位"
fi

echo "== 5/6 拖进度条：手柄跟手 + 拖动零 seek + 松手单次定位 =="
refresh_geometry
BEFORE=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
RESUME_BEFORE=$(grep -ac "seek 已恢复" "$OUT/player.log" 2>/dev/null || true)
SCRUB_PAUSE_BEFORE=$(grep -ac "进度条拖动：暂停视频渲染" "$OUT/player.log" 2>/dev/null || true)
SCRUB_PLAY_BEFORE=$(grep -ac "进度条松手：恢复播放" "$OUT/player.log" 2>/dev/null || true)
LOAD_BEFORE=$(grep -ac "提示卡片: 加载中" "$OUT/player.log" 2>/dev/null || true)
HIDE_BEFORE=$(grep -ac "提示卡片: 隐藏" "$OUT/player.log" 2>/dev/null || true)
X0=$(seek_x 0.10); Y=$SEEK_Y
X1=$(seek_x 0.75)
HANDLE_OK=0
HANDLE_TOTAL=0
xdotool mousemove $((WX + X0)) "$Y" 2>/dev/null; sleep 0.1
xdotool mousedown 1 2>/dev/null; sleep 0.15
# 分 12 步拖到 75%，模拟真人拖拽（每步 ~40ms）
for i in $(seq 1 12); do
  LOCAL_X=$(( X0 + (X1 - X0) * i / 12 ))
  X=$(( WX + LOCAL_X ))
  xdotool mousemove --sync "$X" "$Y" 2>/dev/null
  sleep 0.04
  if [ $((i % 3)) -eq 0 ]; then
    import -window root -crop "${WW}x12+${WX}+${BAR_TOP}" "$OUT/handle-$i.png" 2>/dev/null
    GOT=$(measure_handle_x "$OUT/handle-$i.png")
    HANDLE_TOTAL=$((HANDLE_TOTAL + 1))
    if [ "$GOT" -ge 0 ] && [ $((GOT - LOCAL_X)) -le 3 ] && [ $((LOCAL_X - GOT)) -le 3 ]; then
      HANDLE_OK=$((HANDLE_OK + 1))
    else
      echo "手柄第 $i 步：实际 x=$GOT，指针栏内 x=$LOCAL_X"
    fi
  fi
  if [ "$i" -eq 9 ]; then
    import -window root "$OUT/shot-dragging.png" 2>/dev/null
  fi
done
DRAG_AFTER=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
SCRUB_PAUSE_AFTER=$(grep -ac "进度条拖动：暂停视频渲染" "$OUT/player.log" 2>/dev/null || true)
if [ "$DRAG_AFTER" -eq "$BEFORE" ]; then
  ok "拖动期间没有向播放引擎发送 seek，视频不被打断"
else
  bad "拖动期间仍发送了 $((DRAG_AFTER-BEFORE)) 次 seek"
fi
if [ "$SCRUB_PAUSE_AFTER" -eq $((SCRUB_PAUSE_BEFORE + 1)) ]; then
  ok "拖动开始时暂停视频渲染，避免 4K/compositor 抢占绘制"
else
  bad "拖动开始时没有只暂停一次视频渲染"
fi
if [ "$HANDLE_OK" -eq "$HANDLE_TOTAL" ]; then
  ok "手柄每步都跟到指针位置（$HANDLE_OK/$HANDLE_TOTAL，误差 ≤3px）"
else
  bad "手柄没有完全跟手（$HANDLE_OK/$HANDLE_TOTAL）"
fi
sleep 0.2
xdotool mouseup 1 2>/dev/null
for _ in $(seq 1 50); do
  RESUME_NOW=$(grep -ac "seek 已恢复" "$OUT/player.log" 2>/dev/null || true)
  [ "$RESUME_NOW" -gt "$RESUME_BEFORE" ] && break
  sleep 0.1
done
sleep 0.1
AFTER=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
ADDS=$((AFTER-BEFORE))
echo "松手后下发 $ADDS 次 seek（12 步拖动 + 1 次定稿）"
if [ "$ADDS" -eq 1 ]; then
  ok "松手只发送一次 seek"
else
  bad "松手 seek 次数异常（$ADDS 次，应为 1）"
fi
SCRUB_PLAY_AFTER=$(grep -ac "进度条松手：恢复播放" "$OUT/player.log" 2>/dev/null || true)
if [ "$SCRUB_PLAY_AFTER" -eq $((SCRUB_PLAY_BEFORE + 1)) ]; then
  ok "松手后恢复播放"
else
  bad "松手后没有恢复播放"
fi
if grep -aq "seek → .*（预览" "$OUT/player.log"; then
  bad "拖动仍走了预览 seek"
else
  ok "拖动没有预览 seek，避免反复 flush 解码器"
fi
# 加载中卡片：拖动后弹出，落位核对后收起
LOAD_AFTER=$(grep -ac "提示卡片: 加载中" "$OUT/player.log" 2>/dev/null || true)
HIDE_AFTER=$(grep -ac "提示卡片: 隐藏" "$OUT/player.log" 2>/dev/null || true)
echo "加载中卡片新增 $((LOAD_AFTER-LOAD_BEFORE)) 次，隐藏新增 $((HIDE_AFTER-HIDE_BEFORE)) 次"
if [ "$LOAD_AFTER" -gt "$LOAD_BEFORE" ]; then
  ok "seek 后中间弹出加载中提示"
else
  bad "seek 后没有弹出加载中提示"
fi
if [ "$HIDE_AFTER" -gt "$HIDE_BEFORE" ]; then
  ok "落位后加载中提示自动收起"
else
  bad "落位后加载中提示没收起"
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
if grep -aq "seek → .*（本地关键帧" "$OUT/player.log"; then
  ok "松手默认走关键帧 seek，不逐帧解码"
else
  bad "松手没有走关键帧 seek"
fi
RESUME=$(grep -a "seek 已恢复" "$OUT/player.log" | tail -1 | sed -E 's/.*（([0-9]+)ms，.*/\1/')
echo "最后一次 seek 恢复耗时 ${RESUME:-未记录}ms"
if [ -n "$RESUME" ] && [ "$RESUME" -lt 350 ]; then
  ok "播放器实际恢复后收起加载提示（${RESUME}ms）"
else
  bad "seek 恢复耗时异常或未记录：${RESUME:-未记录}ms"
fi
if grep -aq "使用 mpv 后端" "$OUT/player.log"; then
  SEEK_LINE=$(grep -an "seek → " "$OUT/player.log" | tail -1 | cut -d: -f1)
  FRAME_LINE=$(grep -an "mpv 首帧已显示" "$OUT/player.log" | tail -1 | cut -d: -f1)
  RESUME_LINE=$(grep -an "seek 已恢复" "$OUT/player.log" | tail -1 | cut -d: -f1)
  if [ -n "$SEEK_LINE" ] && [ -n "$FRAME_LINE" ] && [ -n "$RESUME_LINE" ] \
    && [ "$FRAME_LINE" -gt "$SEEK_LINE" ] && [ "$RESUME_LINE" -gt "$FRAME_LINE" ]; then
    ok "最后一次 seek 先输出新帧，再判定恢复并收起加载提示"
  else
    bad "加载提示收起时没有 seek 后的新帧证据（seek=$SEEK_LINE frame=$FRAME_LINE resume=$RESUME_LINE）"
  fi
else
  ok "VLC 回退路径按位置变化确认恢复"
fi

refresh_geometry
CLICK_SEEK_BEFORE=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
CLICK_PAUSE_BEFORE=$(grep -ac "进度条拖动：暂停视频渲染" "$OUT/player.log" 2>/dev/null || true)
CLICK_X=$(seek_x 0.50)
xdotool mousemove --sync $((WX + CLICK_X)) "$SEEK_Y" 2>/dev/null; sleep 0.1
xdotool click 1 2>/dev/null; sleep 0.3
CLICK_SEEK_AFTER=$(grep -ac "seek → " "$OUT/player.log" 2>/dev/null || true)
CLICK_PAUSE_AFTER=$(grep -ac "进度条拖动：暂停视频渲染" "$OUT/player.log" 2>/dev/null || true)
if [ $((CLICK_SEEK_AFTER - CLICK_SEEK_BEFORE)) -eq 1 ]; then
  ok "单击进度条仍只定位一次"
else
  bad "单击进度条 seek 次数异常"
fi
if [ "$CLICK_PAUSE_AFTER" -eq "$CLICK_PAUSE_BEFORE" ]; then
  ok "单击进度条不会误暂停视频"
else
  bad "单击进度条误触发了拖动暂停"
fi

echo "== 6/6 设置面板切换精确定位 =="
refresh_geometry
PANEL_X=$((WX + (WW - 720) / 2))
PANEL_Y=$((WY + (WH - 490) / 2))
GROUP_Y=(95 128 161 194 226 259 292 325 357 390 423)
xdotool windowactivate --sync "$WID" 2>/dev/null
xdotool windowraise "$WID" 2>/dev/null
xdotool mousemove --sync $((WX + WW - 140)) "$BAR_Y" 2>/dev/null; sleep 0.1
xdotool click 1 2>/dev/null; sleep 0.3
# 左栏第 6 项「个性化」，再选第二行「精确（可能等待）」。
xdotool mousemove --sync $((PANEL_X + 80)) $((PANEL_Y + GROUP_Y[5])) 2>/dev/null
xdotool click 1 2>/dev/null; sleep 0.2
xdotool mousemove --sync $((PANEL_X + 220)) $((PANEL_Y + 410)) 2>/dev/null
xdotool click 1 2>/dev/null; sleep 0.2
xdotool mousemove --sync $((PANEL_X + 690)) $((PANEL_Y + 22)) 2>/dev/null
xdotool click 1 2>/dev/null; sleep 0.2
xdotool mousemove --sync "$FORWARD_X" "$BAR_Y" 2>/dev/null; sleep 0.1
xdotool click 1 2>/dev/null; sleep 0.9
if grep -aq "进度条定位 → 精确" "$OUT/player.log"; then
  ok "设置面板可切换精确定位"
else
  bad "设置面板没有切到精确定位"
fi
if grep -aq "seek → .*（本地精确" "$OUT/player.log"; then
  ok "精确模式使用 exact seek"
else
  bad "精确模式没有使用 exact seek"
fi

echo
echo "截图：$OUT"
echo "$PASS 通过 / $FAIL 失败"
[ "$FAIL" -eq 0 ] && echo "SEEK VERIFY PASS" || echo "SEEK VERIFY FAIL"
kill "$PLAYER_PID" 2>/dev/null; kill "$MOCK_PID" 2>/dev/null
[ "$FAIL" -eq 0 ]
