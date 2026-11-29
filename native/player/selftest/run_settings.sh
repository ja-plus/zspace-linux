#!/usr/bin/env bash
# 设置面板接线自测：点开齿轮 → 逐页改设置 → 看日志里是不是真的落到了 libvlc，
# 并用截图比对「图像调节」是否真的改了画面像素。
#
# 为什么单独一个脚本：老的 run_selftest.sh 只用键盘，从来没点过设置面板，
# 所以「面板只画不接、点了没反应」这类问题它一个都发现不了。
#
# 依赖：ffmpeg、xdotool、xwininfo、ImageMagick(import/convert/identify)、python3。
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
OUT="$HERE/out-settings"
MEDIA="$HERE/media"
TEST_MEDIA="$OUT/media"
BIN="$ROOT/target/release/zspace-player"
PORT=${CONTROL_PORT:-13860}
export DISPLAY=${DISPLAY:-:0}

mkdir -p "$OUT" "$MEDIA" "$TEST_MEDIA"
cp "$MEDIA"/*.srt "$TEST_MEDIA"/ 2>/dev/null
if [ ! -f "$TEST_MEDIA/long.mkv" ]; then
  ffmpeg -y -v error -stream_loop 1 -i "$MEDIA/multitrack.mkv" -c copy "$TEST_MEDIA/long.mkv" || exit 1
fi
rm -f "$OUT"/*.png "$OUT"/*.log "$OUT"/*.out "$OUT"/*.txt 2>/dev/null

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
# 日志里有没有这一行（正则）
has() { grep -aqE "$1" "$OUT/player.log" && ok "$2" || bad "$2"; }
hasnt() { grep -aqE "$1" "$OUT/player.log" && bad "$2" || ok "$2"; }

echo "== 0/6 构建 =="
(cd "$ROOT" && cargo build --release) || { echo "FAIL: 构建失败"; exit 1; }

if [ ! -f "$MEDIA/multitrack.mkv" ]; then
  echo "缺少样片 $MEDIA/multitrack.mkv（先跑一次 run_selftest.sh 生成）"
  exit 1
fi

echo "== 1/6 清理残留 =="
cleanup_players
for pid in $(pgrep -f "mock_main.py --media-dir $TEST_MEDIA" 2>/dev/null); do
  case "$pid" in "$$") ;; *) kill "$pid" 2>/dev/null ;; esac
done
sleep 0.3

echo "== 2/6 启动假主进程 + 播放器 =="
python3 "$HERE/mock_main.py" --media-dir "$TEST_MEDIA" --media long.mkv \
  --port "$PORT" --close-after 200 --log "$OUT/mock.jsonl" \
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
if [ -z "$WID" ]; then
  echo "FAIL: 未找到播放器窗口"; grep -a "\[player\]" "$OUT/player.log" | tail -20; exit 1
fi
sleep 3

# 窗口几何 → 算控制栏与设置面板的绝对坐标
read -r WX WY WW WH < <(xdotool getwindowgeometry --shell "$WID" 2>/dev/null |
  awk -F= '/^X=/{x=$2} /^Y=/{y=$2} /^WIDTH=/{w=$2} /^HEIGHT=/{h=$2} END{print x, y, w, h}')
echo "window=($WX,$WY ${WW}x${WH})"
# 控制栏只在播放器是当前窗口时显示：先激活+抖一下鼠标，避免点按钮时点空。
# 不要点击画面中央：那会切换播放/暂停，暂停后 mpv 要等新一帧才刷新视频滤镜。
xdotool windowactivate --sync "$WID" 2>/dev/null
xdotool mousemove --sync $((WX + WW / 2)) $((WY + WH / 2)) 2>/dev/null; sleep 0.15
xdotool mousemove --sync $((WX + WW / 2 + 20)) $((WY + WH / 2)) 2>/dev/null; sleep 0.5
# 齿轮（Btn::More）：右簇从右往左 全屏·音量·齿轮 → 中心 x = 宽 - 140
GEAR_X=$((WX + WW - 140))
GEAR_Y=$((WY + WH - 31))
# 设置面板左栏现有 11 组，组高随面板高度收缩；点击坐标必须跟着布局走。
GROUP_Y=(95 128 161 194 226 259 292 325 357 390 423)
# 设置面板 720x490 在窗口内居中
PX=$((WX + (WW - 720) / 2))
PY=$((WY + (WH - 490) / 2))
bar_state() { xwininfo -root -children 2>/dev/null | grep -E " ${WW}x66\+" | head -1 | awk '{print $1}'; }
click() { xdotool mousemove --sync "$1" "$2" 2>/dev/null; sleep 0.2; xdotool click 1 2>/dev/null; sleep "${3:-0.5}"; }

echo "== 3/6 打开设置面板 =="
echo "点之前控制栏: $(bar_state) $(xwininfo -id $(bar_state) 2>/dev/null | grep -o 'Map State: .*')"
click "$GEAR_X" "$GEAR_Y" 0.8
import -window root "$OUT/panel-default.png" 2>/dev/null
has "\[bar\] 设置面板打开" "点击齿轮后打开设置面板"

echo "== 4/6 HDR/杜比页：三档必须落到不同 mpv 属性 =="
click $((PX + 80)) $((PY + GROUP_Y[1])) 0.6
import -window root "$OUT/panel-hdr.png" 2>/dev/null
if [ -s "$OUT/panel-hdr.png" ]; then
  ok "HDR/杜比设置页已渲染（截图可核对 SDR 不变说明）"
else
  bad "缺少 HDR/杜比设置页截图"
fi
check_hdr_mode() {
  local label=$1 curve=$2 peak=$3 recovery=$4 row_y=$5
  click $((PX + 400)) $((PY + row_y)) 2.0
  if python3 - "$PLAYER_PID" "$OUT/hdr-modes.jsonl" "$label" "$curve" "$peak" "$recovery" <<'PY'
import json
import pathlib
import socket
import sys

player_pid, output, label, curve, peak, recovery = sys.argv[1:]
sock_path = next(pathlib.Path("/tmp").glob(f"zspace-mpv-{player_pid}-*.sock"), None)
if sock_path is None:
    raise SystemExit("找不到 mpv IPC socket")
sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.settimeout(2)
sock.connect(str(sock_path))
stream = sock.makefile("rwb", buffering=0)
request_id = 0

def query(prop):
    global request_id
    request_id += 1
    stream.write((json.dumps({"command": ["get_property", prop], "request_id": request_id}) + "\n").encode())
    while True:
        reply = json.loads(stream.readline())
        if reply.get("request_id") == request_id:
            if reply.get("error") != "success":
                raise RuntimeError(reply)
            return reply.get("data")

actual = {
    "mode": label,
    "tone_mapping": query("tone-mapping"),
    "hdr_compute_peak": query("hdr-compute-peak"),
    "hdr_contrast_recovery": query("hdr-contrast-recovery"),
}
expected = {
    "mode": label,
    "tone_mapping": curve,
    "hdr_compute_peak": peak == "yes",
    "hdr_contrast_recovery": float(recovery),
}
with open(output, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(actual, ensure_ascii=False) + "\n")
print(f"{label}: {actual}")
sock.close()
raise SystemExit(0 if actual == expected else 1)
PY
  then
    ok "$label 模式真实写入 mpv（$curve / peak=$peak / recovery=$recovery）"
  else
    bad "$label 模式没有落到 mpv 属性"
  fi
}
check_hdr_mode "兼容" auto no 0 132
check_hdr_mode "HDR" spline yes 0.5 226
check_hdr_mode "杜比" bt.2390 yes 1.0 320
import -window root "$OUT/panel-dolby.png" 2>/dev/null
check_hdr_mode "兼容" auto no 0 132
has ":mpv-vo=gpu-next" "mpv 保持 gpu-next 视频输出"
REOPENS=$(grep -acE "HDR/杜比模式：按 .* 重开媒体" "$OUT/player.log" || true)
if [ "$REOPENS" -eq 3 ]; then
  ok "三次模式变更都按当前位置重开媒体"
else
  bad "模式切换重开次数异常：$REOPENS（期望 3）"
fi

echo "== 5/6 图像页：把亮度拉到最小 =="
# 左栏第 3 项（图像）：panel 内 (80, 185)
click $((PX + 80)) $((PY + GROUP_Y[2])) 0.6
import -window root "$OUT/panel-image.png" 2>/dev/null
PROGRESS=$(python3 - "$OUT/mock.jsonl" <<'PY'
import json, sys
sec = 0.0
for line in open(sys.argv[1]):
    try:
        msg = json.loads(line).get("msg", {})
    except json.JSONDecodeError:
        continue
    if msg.get("f_type") == 4 and msg.get("s_type") == 3:
        sec = max(sec, float(msg.get("sec") or 0))
print(sec)
PY
)
if awk -v v="$PROGRESS" 'BEGIN{exit !(v>1)}'; then
  ok "打开图像设置前视频持续播放 (${PROGRESS}s)"
else
  bad "打开图像设置前视频没有持续播放 (${PROGRESS}s)"
fi
# 亮度轨道的左端：x0 = SIDE_W+120 = 298，y = 160
click $((PX + 305)) $((PY + 160)) 1.2
import -window root "$OUT/panel-bright-0.png" 2>/dev/null
has "图像调节 → \[-[0-9]+, 0, 0, 0\]" "亮度滑杆写到了 libvlc adjust"
has "图像调节 → .*已写到 vout" "adjust 确认写进了 vout（读回值比对）"

echo "== 6/6 其余各页 =="
# 声道（左栏第 1 项）：选「立体声」第 2 行
click $((PX + 80)) $((PY + GROUP_Y[0])) 0.5
click $((PX + 400)) $((PY + 207)) 0.8
has "声道 → 面板第 1 项（引擎实际声道码 1）" "声道切到立体声并被引擎接受"
# 解码（左栏第 4 项）：选「软解码」
click $((PX + 80)) $((PY + GROUP_Y[3])) 0.5
click $((PX + 400)) $((PY + 240)) 2.0
has "切到软解码：按 .* 重开媒体" "软解码触发媒体重开"
has ":mpv-hwdec=none" "软解码带了 mpv-hwdec=none"
# 解封装（左栏第 5 项）：选「原生解封装」
click $((PX + 80)) $((PY + GROUP_Y[4])) 0.5
click $((PX + 400)) $((PY + 230)) 2.0
has "解封装方式：按 .* 重开媒体" "原生解封装触发媒体重开"
has ":mpv-demuxer=lavf" "原生解封装带了 mpv-demuxer=lavf"

# 色调：把亮度恢复中性，再拉到右端，避免近黑画面掩盖色相变化。
click $((PX + 80)) $((PY + GROUP_Y[2])) 0.5
click $((PX + 480)) $((PY + 160)) 0.8
import -window root "$OUT/before-hue.png" 2>/dev/null
click $((PX + 630)) $((PY + 252)) 1.2
has "图像调节 → \[-?[0-9]+, 0, [0-9]+, 0\]" "色调滑杆写进了 libvlc"
import -window root "$OUT/after-hue.png" 2>/dev/null

# 个性化（左栏第 6 项）：快进步长 + 一档
click $((PX + 80)) $((PY + GROUP_Y[5])) 0.5
# 「+」按钮：bx=470 bw=92 → 470+92+12+34=608 起，宽 30
click $((PX + 623)) $((PY + 150)) 0.6
has "快进快退步长 → 15s" "快进步长步进器生效"

# 回到「图像」页点「重置」，把四项调回 0（顺便验证重置按钮），再关面板看画面
click $((PX + 80)) $((PY + GROUP_Y[2])) 0.5
click $((PX + 658)) $((PY + 445)) 1.2
has "图像调节已重置" "重置按钮把四项调回 0"

# 点面板自己的关闭叉，避免同点齿轮又重开面板。
click $((PX + 674)) $((PY + 28)) 1.2
import -window root "$OUT/after-all.png" 2>/dev/null
xwininfo -id "$WID" > "$OUT/window-info.txt" 2>&1

# 画面区（去掉上下 120px 的标题/控制栏）亮度标准差 > 0.15 表示还有画面
SD=$(convert "$OUT/after-all.png" -crop "${WW}x$((WH-160))+${WX}+$((WY+80))" +repage \
      -colorspace Gray -format "%[fx:standard_deviation]" info: 2>/dev/null)
if awk -v v="$SD" 'BEGIN{exit !(v>0.15)}'; then
  ok "改完所有设置后画面仍在正常播放 (stddev=$SD)"
elif grep -aq "覆盖层: 结束页" "$OUT/player.log"; then
  # 45 秒样片被这一串点击跑完了，停在结束页是正常的（结束页本身就是暗底）
  ok "说完设置后片子已播完，停在结束页 (stddev=$SD)"
else
  bad "改完设置后画面异常 (stddev=$SD)"
fi

# 亮度拉到最小应当让整幅画面明显变暗：前两张面板截图对比视频区平均亮度
# 面板宽 720，取左侧面板外的视频条带，避免深色面板稀释亮度差异。
VIDEO_CROP_W=$((WW > 720 ? (WW - 720) / 2 : 200))
B0=$(convert "$OUT/panel-image.png" -crop "${VIDEO_CROP_W}x560+${WX}+$((WY+80))" +repage \
      -colorspace Gray -format "%[fx:mean]" info: 2>/dev/null)
B1=$(convert "$OUT/panel-bright-0.png" -crop "${VIDEO_CROP_W}x560+${WX}+$((WY+80))" +repage \
      -colorspace Gray -format "%[fx:mean]" info: 2>/dev/null)
echo "画面平均亮度：调节前 $B0 → 亮度-100 后 $B1"
if awk -v a="$B0" -v b="$B1" 'BEGIN{exit !(b<a*0.85)}'; then
  ok "亮度 -100 真的把画面压暗了 (${B0} → ${B1})"
else
  bad "亮度调节没有改变画面 (${B0} → ${B1})"
fi

# 色调拉到右端后，R/G/B 三通道的均值比例应当明显改变（色相真的转了）
if [ -f "$OUT/before-hue.png" ] && [ -f "$OUT/after-hue.png" ]; then
  # 只取左侧纯红色条带；整条测试图混合多种颜色，色相旋转后均值可能相互抵消。
  H0=$(convert "$OUT/before-hue.png" -crop "120x400+${WX}+$((WY+80))" +repage \
        -format "%[fx:mean.r/max(mean.g,0.001)],%[fx:mean.b/max(mean.g,0.001)]" info: 2>/dev/null)
  H1=$(convert "$OUT/after-hue.png" -crop "120x400+${WX}+$((WY+80))" +repage \
        -format "%[fx:mean.r/max(mean.g,0.001)],%[fx:mean.b/max(mean.g,0.001)]" info: 2>/dev/null)
  echo "色相通道比 R/G,B/G：$H0 → $H1"
  R0=${H0%%,*}; R1=${H1%%,*}
  if awk -v a="$R0" -v b="$R1" 'BEGIN{d=a-b; if(d<0)d=-d; exit !(d>0.05)}'; then
    ok "色调滑杆真的改变了画面色相 (R/G $R0 → $R1)"
  else
    bad "色调没有改变画面色相 (R/G $R0 → $R1)"
  fi
fi

echo
echo "截图：$OUT"
echo "$PASS 通过 / $FAIL 失败"
[ "$FAIL" -eq 0 ] && echo "SETTINGS VERIFY PASS" || echo "SETTINGS VERIFY FAIL"
kill "$PLAYER_PID" 2>/dev/null
kill "$MOCK_PID" 2>/dev/null
[ "$FAIL" -eq 0 ]
