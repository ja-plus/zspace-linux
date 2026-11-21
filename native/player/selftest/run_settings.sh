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
BIN="$ROOT/target/release/zspace-player"
PORT=${CONTROL_PORT:-13860}
export DISPLAY=${DISPLAY:-:0}

mkdir -p "$OUT" "$MEDIA"
rm -f "$OUT"/*.png "$OUT"/*.log "$OUT"/*.out "$OUT"/*.txt 2>/dev/null

PASS=0
FAIL=0
ok()  { PASS=$((PASS+1)); echo "[PASS] $1"; }
bad() { FAIL=$((FAIL+1)); echo "[FAIL] $1"; }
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
for pid in $(pgrep -x zspace-player 2>/dev/null); do kill "$pid" 2>/dev/null; done
for pid in $(pgrep -f "mock_main.py --media-dir $MEDIA" 2>/dev/null); do
  case "$pid" in "$$") ;; *) kill "$pid" 2>/dev/null ;; esac
done
sleep 0.3

echo "== 2/6 启动假主进程 + 播放器 =="
python3 "$HERE/mock_main.py" --media-dir "$MEDIA" --media multitrack.mkv \
  --port "$PORT" --close-after 200 --log "$OUT/mock.jsonl" \
  > "$OUT/mock.out" 2>&1 &
MOCK_PID=$!
trap 'kill $MOCK_PID 2>/dev/null; for pid in $(pgrep -x zspace-player 2>/dev/null); do kill $pid 2>/dev/null; done' EXIT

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
# 控制栏只在播放器是当前窗口时显示：先激活+抖一下鼠标，否则点按钮会点空
xdotool windowactivate --sync "$WID" 2>/dev/null
xdotool mousemove --sync $((WX + WW / 2)) $((WY + WH / 2)) 2>/dev/null; sleep 0.15
xdotool click 1 2>/dev/null; sleep 0.4
xdotool mousemove --sync $((WX + WW / 2)) $((WY + WH / 2)) 2>/dev/null; sleep 0.15
xdotool mousemove --sync $((WX + WW / 2 + 20)) $((WY + WH / 2)) 2>/dev/null; sleep 0.5
# 齿轮（Btn::More）：右簇从右往左 全屏·音量·齿轮 → 中心 x = 宽 - 140
GEAR_X=$((WX + WW - 140))
GEAR_Y=$((WY + WH - 31))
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

echo "== 4/6 HDR/杜比页：杜比模式 =="
# 左栏第 2 项（HDR/杜比）：panel 内 (80, 140)
click $((PX + 80)) $((PY + 140)) 0.6
import -window root "$OUT/panel-hdr.png" 2>/dev/null
# 第 3 行「杜比模式」：panel 内约 (400, 300)
click $((PX + 400)) $((PY + 300)) 1.5
import -window root "$OUT/panel-dolby.png" 2>/dev/null
has "HDR/杜比模式：按 [0-9.]+s 重开媒体" "杜比模式真的触发了媒体重开"
has ":vout=gl,any" "杜比模式把视频输出切到 gl"

echo "== 5/6 图像页：把亮度拉到最小 =="
# 左栏第 3 项（图像）：panel 内 (80, 185)
click $((PX + 80)) $((PY + 185)) 0.6
import -window root "$OUT/panel-image.png" 2>/dev/null
# 亮度轨道的左端：x0 = SIDE_W+120 = 298，y = 160
click $((PX + 305)) $((PY + 160)) 1.2
import -window root "$OUT/panel-bright-0.png" 2>/dev/null
has "图像调节 → \[-[0-9]+, 0, 0, 0\]" "亮度滑杆写到了 libvlc adjust"
has "图像调节 → .*已写到 vout" "adjust 确认写进了 vout（读回值比对）"

echo "== 6/6 其余各页 =="
# 声道（左栏第 1 项）：选「立体声」第 2 行
click $((PX + 80)) $((PY + 95)) 0.5
click $((PX + 400)) $((PY + 207)) 0.8
has "声道 → 面板第 1 项（libvlc 实际声道码 1）" "声道切到立体声并被 libvlc 接受"
# 解码（左栏第 4 项）：选「软解码」
click $((PX + 80)) $((PY + 230)) 0.5
click $((PX + 400)) $((PY + 240)) 2.0
has "切到软解码：按 .* 重开媒体" "软解码触发媒体重开"
has ":avcodec-hw=none" "软解码带了 avcodec-hw=none"
# 解封装（左栏第 5 项）：选「原生解封装」
click $((PX + 80)) $((PY + 275)) 0.5
click $((PX + 400)) $((PY + 230)) 2.0
has "解封装方式：按 .* 重开媒体" "原生解封装触发媒体重开"
has ":demux=avformat" "原生解封装带了 demux=avformat"

# 色调：拉到右端，色相应明显变化（libvlc 的 hue 是角度，验证 float 通道真的生效）
click $((PX + 80)) $((PY + 185)) 0.5
import -window root "$OUT/before-hue.png" 2>/dev/null
click $((PX + 630)) $((PY + 252)) 1.2
has "图像调节 → \[-?[0-9]+, 0, [0-9]+, 0\]" "色调滑杆写进了 libvlc"
import -window root "$OUT/after-hue.png" 2>/dev/null

# 个性化（左栏第 6 项）：快进步长 + 一档
click $((PX + 80)) $((PY + 320)) 0.5
# 「+」按钮：bx=470 bw=92 → 470+92+12+34=608 起，宽 30
click $((PX + 623)) $((PY + 150)) 0.6
has "快进快退步长 → 15s" "快进步长步进器生效"

# 回到「图像」页点「重置」，把四项调回 0（顺便验证重置按钮），再关面板看画面
click $((PX + 80)) $((PY + 185)) 0.5
click $((PX + 658)) $((PY + 445)) 1.2
has "图像调节已重置" "重置按钮把四项调回 0"

# 关面板，确认画面还在播（没有黑屏/错误页）
click "$GEAR_X" "$GEAR_Y" 1.2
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
B0=$(convert "$OUT/panel-image.png" -crop "800x560+${WX}+$((WY+80))" +repage \
      -colorspace Gray -format "%[fx:mean]" info: 2>/dev/null)
B1=$(convert "$OUT/panel-bright-0.png" -crop "800x560+${WX}+$((WY+80))" +repage \
      -colorspace Gray -format "%[fx:mean]" info: 2>/dev/null)
echo "画面平均亮度：调节前 $B0 → 亮度-100 后 $B1"
if awk -v a="$B0" -v b="$B1" 'BEGIN{exit !(b<a*0.85)}'; then
  ok "亮度 -100 真的把画面压暗了 (${B0} → ${B1})"
else
  bad "亮度调节没有改变画面 (${B0} → ${B1})"
fi

# 色调拉到右端后，R/G/B 三通道的均值比例应当明显改变（色相真的转了）
if [ -f "$OUT/before-hue.png" ] && [ -f "$OUT/after-hue.png" ]; then
  H0=$(convert "$OUT/before-hue.png" -crop "800x400+${WX}+$((WY+80))" +repage \
        -format "%[fx:mean.r/max(mean.g,0.001)],%[fx:mean.b/max(mean.g,0.001)]" info: 2>/dev/null)
  H1=$(convert "$OUT/after-hue.png" -crop "800x400+${WX}+$((WY+80))" +repage \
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
