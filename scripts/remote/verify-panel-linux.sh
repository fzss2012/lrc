#!/usr/bin/env bash
# verify-panel-linux.sh -- Linux 控制面板（lrc-panel-linux）端到端验收（真实 X11）
#
# 每步打印 PASS/FAIL，全部通过退出码 0；流程：
#   1) --dump-layout 校验控件清单并算点击坐标；启动面板、窗口几何、截图像素断言
#   2) 服务启停（host 进程 + 端口 + 监督器 status）；重启（PID 变化）
#   3) 远程视口（lrc-client-linux 进程 + 窗口）
#   4) 单实例 / 关窗缩后台 / 唤回 / 开机自启复选框 / 退出清理
#   5) --hidden 启动 + 单实例唤回
#   6) systemd 托管模式只读冒烟（不 stop/restart 现有 lrc-host-linux 服务）
#
# 隔离：HOME/XDG_CONFIG_HOME/XDG_RUNTIME_DIR 全部改到 mktemp 目录，只用一个临时端口
# 17880（IPC 17898）；二进制复制到临时 bin，面板只认“自己同目录”的 host/client。
#
# 用法：
#   scripts/remote/verify-panel-linux.sh                 # 默认 ./target/release
#   scripts/remote/verify-panel-linux.sh --build         # 先 cargo build --release
#   scripts/remote/verify-panel-linux.sh --bin /tmp/lrc/target/release
#   scripts/remote/verify-panel-linux.sh --display :1 --xauthority /run/user/1000/gdm/Xauthority
#   scripts/remote/verify-panel-linux.sh --keep          # 保留临时目录（排障）
#
# 依赖：X11 会话、xdotool、xwd、ffmpeg、python3；端口 17880/17898/17881/17897 必须空闲。
# 产物：/tmp/lrc-panel-verify/*.png（截图，不提交仓库）；临时环境结束后自动清理。
set -uo pipefail

# cargo/rustc 通常装在 ~/.cargo/bin，非登录 shell 的 PATH 里可能没有
if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
  export PATH="$HOME/.cargo/bin:$PATH"
fi

BIN_DIR="./target/release"
DISPLAY_ID="${DISPLAY:-:1}"
XAUTH="${XAUTHORITY:-/run/user/$(id -u)/gdm/Xauthority}"
SHOT_DIR=/tmp/lrc-panel-verify
DO_BUILD=0
KEEP=0

PANEL_PORT=17880
IPC_PORT=17898
SYS_PORT=17881
SYS_IPC_PORT=17897
PASSWORD=1234
PANEL_ADDR="127.0.0.1:$PANEL_PORT"
CONTROLS="status btn_toggle btn_restart btn_tunnel btn_settings addr_input btn_viewer chk_autostart btn_quit"

PASS_COUNT=0
FAIL_COUNT=0
SKIP_COUNT=0
START_TS=$(date +%s)

usage() { sed -n "2,23p" "$0" | sed -E "s/^# ?//"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --bin) BIN_DIR=$2; shift 2 ;;
    --display) DISPLAY_ID=$2; shift 2 ;;
    --xauthority) XAUTH=$2; shift 2 ;;
    --build) DO_BUILD=1; shift ;;
    --keep) KEEP=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "未知参数: $1"; usage; exit 2 ;;
  esac
done

say() { printf "\n== %s ==\n" "$*"; }
ok()  { PASS_COUNT=$((PASS_COUNT + 1)); printf "  [PASS] %s\n" "$*"; }
bad() { FAIL_COUNT=$((FAIL_COUNT + 1)); printf "  [FAIL] %s\n" "$*"; }
skip(){ SKIP_COUNT=$((SKIP_COUNT + 1)); printf "  [SKIP] %s\n" "$*"; }
have() { command -v "$1" >/dev/null 2>&1; }

REAL_HOME="${HOME:-}"
if [ -z "$REAL_HOME" ]; then REAL_HOME=$(getent passwd "$(id -u)" | cut -d: -f6); fi
REAL_RUNTIME="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
# systemd 检查/操作要用「真实会话环境」：脚本后面会把 XDG_RUNTIME_DIR 换到临时目录，
# 而 systemctl --user 依赖真实 XDG_RUNTIME_DIR/$DBUS_SESSION_BUS_ADDRESS（干净 shell 里可能都没有）。
SYSTEMCTL_ENV=(env "XDG_RUNTIME_DIR=$REAL_RUNTIME")
if [ -S "$REAL_RUNTIME/bus" ]; then SYSTEMCTL_ENV+=("DBUS_SESSION_BUS_ADDRESS=unix:path=$REAL_RUNTIME/bus"); fi
if [ -n "$REAL_HOME" ]; then SYSTEMCTL_ENV+=("HOME=$REAL_HOME"); fi
export DISPLAY="$DISPLAY_ID"
if [ -f "$XAUTH" ]; then export XAUTHORITY="$XAUTH"; fi

WORK=""
PANEL_PID=""
PANEL2_PID=""
VIEWER_PID=""
WIN=""
LAST_PPM=""

kill_matching() { # 按完整临时路径杀进程（不要用 pkill -f 裸名字，避免误伤脚本自己的命令行）
  local pat=$1 pid
  for pid in $(pgrep -f -- "$pat" 2>/dev/null); do
    if [ "$pid" != "$" ]; then kill -9 "$pid" 2>/dev/null; fi
  done
}
cleanup() {
  set +e
  if [ -n "$VIEWER_PID" ]; then kill -9 "$VIEWER_PID" 2>/dev/null; fi
  if [ -n "$PANEL_PID" ]; then kill -9 "$PANEL_PID" 2>/dev/null; fi
  if [ -n "$PANEL2_PID" ]; then kill -9 "$PANEL2_PID" 2>/dev/null; fi
  if [ -n "$WORK" ]; then
    # 先杀 client/面板、再杀 host：不用 pkill -f 裸名字（会误伤脚本自身命令行）
    kill_matching "$WORK/bin/lrc-client-linux"
    kill_matching "$WORK/bin/lrc-panel-linux"
    kill_matching "$WORK/bin/lrc-host-linux"
  fi
  wait 2>/dev/null
  if [ -n "$WORK" ] && [ "$KEEP" = 0 ]; then
    rm -rf "$WORK"
  elif [ -n "$WORK" ]; then
    say "保留临时目录：$WORK"
  fi
}
trap cleanup EXIT

# ---------- 通用断言/操作 ----------
port_open() { python3 "$HELPER" port "$1" >/dev/null 2>&1; }
port_closed() { ! port_open "$1"; }
pid_alive() { kill -0 "$1" 2>/dev/null; }
pid_gone() { ! kill -0 "$1" 2>/dev/null; }
file_exists() { [ -e "$1" ]; }
file_missing() { [ ! -e "$1" ]; }
host_pids() { pgrep -f -- "$HOST_BIN" 2>/dev/null; }
viewer_pids() { pgrep -f -- "$CLIENT_BIN" 2>/dev/null; }
host_started() { [ -n "$(host_pids)" ]; }
host_stopped() { [ -z "$(host_pids)" ]; }
viewer_started() { [ -n "$(viewer_pids)" ]; }
viewer_stopped() { [ -z "$(viewer_pids)" ]; }
panel_count() { pgrep -f -- "$PANEL_BIN" 2>/dev/null | wc -l | tr -d " "; }
ipc_get() { python3 "$HELPER" ipc "$1" "$2" 2>/dev/null; }

wait_until() { # 秒数 描述 命令...
  local secs=$1 desc=$2 i
  shift 2
  for ((i = 0; i < secs * 10; i++)); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 0.1
  done
  printf "   （等待超时：%s）\n" "$desc"
  return 1
}

visible_win() { # 进程 id（不给 = 按 WM_CLASS 找；class 是 LrcPanel，instance 是 lrc-panel）
  if [ -n "${1:-}" ]; then
    xdotool search --onlyvisible --pid "$1" 2>/dev/null | tail -1
  else
    xdotool search --onlyvisible --class LrcPanel 2>/dev/null | tail -1
  fi
}

find_panel_win() {
  printf "%s\n" "$(xdotool search --onlyvisible --pid "${1:-$PANEL_PID}" 2>/dev/null | tail -1)"
}

no_visible_win() { # 该进程没有可见窗口（只认 _NET_WM_PID）
  [ -z "$(xdotool search --onlyvisible --pid "$1" 2>/dev/null)" ]
}

wait_win() { # 进程 id 秒数 -> 打印窗口 id（只认 _NET_WM_PID，避免抓到别的面板窗口）
  local pid=$1 secs=${2:-8} i wid
  for ((i = 0; i < secs * 10; i++)); do
    wid=$(xdotool search --onlyvisible --pid "$pid" 2>/dev/null | tail -1)
    if [ -n "$wid" ]; then printf "%s\n" "$wid"; return 0; fi
    sleep 0.1
  done
  return 1
}

wait_win_name() { # 标题正则 秒数 -> 打印窗口 id（lrc-client-linux 只设 WM_NAME，没有 _NET_WM_PID）
  local pat=$1 secs=${2:-8} i wid
  for ((i = 0; i < secs * 10; i++)); do
    wid=$(xdotool search --onlyvisible --name "$pat" 2>/dev/null | tail -1)
    if [ -n "$wid" ]; then printf "%s\n" "$wid"; return 0; fi
    sleep 0.1
  done
  return 1
}

# 注意：不要用 xdotool getwindowgeometry —— 它给的坐标受 WM frame 影响（实测差十几~几十像素），
# 点按钮会点空。用 xwininfo 的客户区绝对坐标 + --dump-layout 的逻辑坐标。
win_size() {
  xwininfo -id "$1" 2>/dev/null | awk '/^  Width:/{w=$2} /^  Height:/{h=$2} END{print w, h}'
}
win_xy() {
  xwininfo -id "$1" 2>/dev/null | awk '/Absolute upper-left X:/{x=$4} /Absolute upper-left Y:/{y=$4} END{print x, y}'
}

layout_has() { awk -v n="$1" '$1 == n {found = 1} END {exit !found}' "$LAYOUT"; }
layout_win() { awk '$1 == "window" {print $2, $3; found = 1} END {exit !found}' "$LAYOUT"; }
layout_center() {
  awk -v n="$1" '$1 == n {printf "%d %d", $2 + $4 / 2, $3 + $5 / 2; found = 1} END {exit !found}' "$LAYOUT"
}

layout_box() { # x,y,w,h（截图差异区域用）
  awk -v n="$1" '$1 == n {printf "%s,%s,%s,%s", $2, $3, $4, $5; found = 1} END {exit !found}' "$LAYOUT"
}

click_control() { # 控件名（坐标 = --dump-layout 区域中心，按窗口实际 scale 换算）
  local name=$1 center cx cy geo wx wy ax ay
  center=$(layout_center "$name") || { bad "布局里没有控件 $name"; return 1; }
  read -r cx cy <<<"$center"
  WIN=$(find_panel_win)
  if [ -z "$WIN" ]; then bad "找不到面板窗口（点 $name）"; return 1; fi
  xdotool windowactivate --sync "$WIN" 2>/dev/null || xdotool windowraise "$WIN" 2>/dev/null
  geo=$(win_xy "$WIN")
  read -r wx wy <<<"$geo"
  ax=$(awk -v v="$cx" -v s="${SCALE:-1}" 'BEGIN {printf "%d", v * s}')
  ay=$(awk -v v="$cy" -v s="${SCALE:-1}" 'BEGIN {printf "%d", v * s}')
  if ! xdotool mousemove --sync $((wx + ax)) $((wy + ay)) click 1; then
    bad "点击 $name 失败"
    return 1
  fi
  sleep 0.4
  return 0
}

shot() { # 名字 [窗口 id] -> 打印 PPM 路径
  local name=$1
  local wid=${2:-$WIN}
  local out="$SHOT_DIR/$name"
  if [ -z "$wid" ]; then return 1; fi
  # 先激活/置顶：XGetImage 对被遮挡区域拿到的是屏幕像素（不是窗口自己的内容），
  # 桌面上同时开着正式面板时，不置顶会截到别人的画面（实测两态截图一模一样）。
  xdotool windowactivate --sync "$wid" 2>/dev/null || xdotool windowraise "$wid" 2>/dev/null
  sleep 0.15
  xwd -id "$wid" -silent -out "$out.xwd" 2>/dev/null || return 1
  ffmpeg -v error -y -i "$out.xwd" "$out.png" >/dev/null 2>&1 || return 1
  ffmpeg -v error -y -i "$out.xwd" "$out.ppm" >/dev/null 2>&1 || return 1
  rm -f "$out.xwd"
  printf "%s\n" "$out.ppm"
}

shot_assert() { # 名字 描述 [窗口 id]
  local name=$1 desc=$2 wid=${3:-$WIN}
  LAST_PPM=$(shot "$name" "$wid")
  if [ -z "$LAST_PPM" ]; then bad "$desc：xwd/ffmpeg 截图失败"; return 1; fi
  if python3 "$HELPER" shot "$LAST_PPM" >/dev/null 2>&1; then
    ok "$desc（截图 $name.png）"
  else
    bad "$desc：像素断言失败"
    python3 "$HELPER" shot "$LAST_PPM" | sed "s/^/    /"
  fi
}

assert_state_diff() { # 暂停 ppm 运行 ppm 描述
  local region
  region=$(layout_box status)
  if [ -z "$region" ]; then bad "$3（布局里没有 status 区域）"; return; fi
  if python3 "$HELPER" diff "$1" "$2" --region "$region" --min-changed 0.01 | sed "s/^/    /"; then
    ok "$3"
  else
    bad "$3"
  fi
}

# ================= 0) 准备 =================
say "准备环境"
NEED_BUILD=0
for f in "$BIN_DIR/lrc-panel-linux" "$BIN_DIR/lrc-host-linux" "$BIN_DIR/lrc-client-linux"; do
  if [ ! -x "$f" ]; then NEED_BUILD=1; fi
done
if [ "$DO_BUILD" = 1 ] || { [ "$NEED_BUILD" = 1 ] && [ "$BIN_DIR" = "./target/release" ]; }; then
  echo "  cargo build --release -p lrc-linux -p lrc-panel-linux --bins"
  if ! cargo build --release -p lrc-linux -p lrc-panel-linux --bins; then bad "构建失败"; exit 1; fi
  BIN_DIR=./target/release
fi
PANEL_BIN="$BIN_DIR/lrc-panel-linux"
HOST_BIN="$BIN_DIR/lrc-host-linux"
CLIENT_BIN="$BIN_DIR/lrc-client-linux"
HELPER="$(cd "$(dirname "$0")" && pwd)/panel_assert.py"
WM_DELETE="$(cd "$(dirname "$0")" && pwd)/wm_delete.py"
for f in "$PANEL_BIN" "$HOST_BIN" "$CLIENT_BIN" "$HELPER" "$WM_DELETE"; do
  if [ ! -e "$f" ]; then bad "缺少 $f（先 --build 或检查 --bin）"; exit 1; fi
done
for t in xdotool xwd ffmpeg python3; do
  if ! have "$t"; then bad "缺少工具 $t"; exit 1; fi
done
if have xdpyinfo && ! xdpyinfo >/dev/null 2>&1; then
  bad "X 连不上：DISPLAY=$DISPLAY_ID XAUTHORITY=${XAUTHORITY:-<无>}"
  exit 1
fi
# 上一次异常中断留下的测试进程/临时端口（只清我们自己的 /tmp/lrc-panel-verify.* 路径）
for pid in $(pgrep -f '/tmp/lrc-panel-verify\..*/bin/lrc-' 2>/dev/null); do
  if [ "$pid" != "$" ]; then kill -9 "$pid" 2>/dev/null; fi
done
sleep 0.3
if pgrep -x lrc-panel-linux >/dev/null 2>&1; then
  echo "   提示：当前已有 lrc-panel-linux 在跑；脚本用隔离 HOME/XDG，不会干扰它（窗口查找优先按 --pid）"
fi
for p in "$PANEL_PORT" "$IPC_PORT" "$SYS_PORT" "$SYS_IPC_PORT"; do
  if port_open "$p"; then bad "端口 $p 已被占用（先清理上次测试）"; exit 1; fi
done
ok "工具/X11/端口就绪（DISPLAY=$DISPLAY_ID）"

mkdir -p "$SHOT_DIR" || { bad "建不了 $SHOT_DIR"; exit 1; }
rm -f "$SHOT_DIR"/*.xwd "$SHOT_DIR"/*.png "$SHOT_DIR"/*.ppm 2>/dev/null
WORK=$(mktemp -d /tmp/lrc-panel-verify.XXXXXX) || { bad "mktemp 失败"; exit 1; }
HOME_DIR="$WORK/home"
CFG_HOME="$HOME_DIR/.config"
RUNTIME_DIR="$WORK/runtime"
mkdir -p "$CFG_HOME/lrc" "$RUNTIME_DIR" "$WORK/bin"
chmod 700 "$RUNTIME_DIR"
cp "$PANEL_BIN" "$HOST_BIN" "$CLIENT_BIN" "$WORK/bin/"
PANEL_BIN="$WORK/bin/lrc-panel-linux"
HOST_BIN="$WORK/bin/lrc-host-linux"
CLIENT_BIN="$WORK/bin/lrc-client-linux"
cat > "$CFG_HOME/lrc/config.txt" <<CFGEOF
# verify-panel-linux.sh 的临时配置（HOME 隔离，别提交）
password=$PASSWORD
listen_port=$PANEL_PORT
display=:1
monitor=
region=
video=off
video_bitrate=4000000
video_max_fps=30
ssh_host=
ssh_config=
remote_port=17800
systemd_unit=
ipc_port=$IPC_PORT
CFGEOF
PANEL_ENV=(env "HOME=$HOME_DIR" "XDG_CONFIG_HOME=$CFG_HOME" "XDG_RUNTIME_DIR=$RUNTIME_DIR" "USER=$(id -un)" "DISPLAY=$DISPLAY_ID" "PATH=$PATH")
if [ -n "${XAUTHORITY:-}" ]; then PANEL_ENV+=("XAUTHORITY=$XAUTHORITY"); fi
ok "隔离环境就绪（$WORK）"

# ================= 1) --dump-layout =================
say "1/11 --dump-layout：控件清单 + 点击坐标"
LAYOUT="$WORK/layout.txt"
"${PANEL_ENV[@]}" "$PANEL_BIN" --dump-layout >"$LAYOUT" 2>"$WORK/dump-layout.err"
if [ ! -s "$LAYOUT" ]; then
  bad "--dump-layout 没有输出"
  sed "s/^/    /" "$WORK/dump-layout.err" | tail -10
  exit 1
fi
MISSING=""
for c in $CONTROLS; do layout_has "$c" || MISSING="$MISSING $c"; done
if [ -z "$MISSING" ]; then ok "9 个控件齐全（$CONTROLS）"; else bad "缺控件:$MISSING"; fi
read -r LW LH < <(layout_win)
if [ -n "${LW:-}" ] && [ -n "${LH:-}" ]; then ok "布局窗口 ${LW}x${LH} 逻辑像素"; else bad "布局里没有 window 行"; LW=660; LH=600; fi
printf "  控件中心坐标：\n"
for c in $CONTROLS; do printf "    %-14s %s\n" "$c" "$(layout_center "$c")"; done

# ================= 2) 启动面板 =================
say "2/11 启动面板：窗口几何 + 截图"
"${PANEL_ENV[@]}" "$PANEL_BIN" --legacy >"$WORK/panel.log" 2>&1 &
PANEL_PID=$!
WIN=$(wait_win "$PANEL_PID" 8) || true
if [ -z "$WIN" ]; then
  bad "面板窗口没有出现"
  sed "s/^/    /" "$WORK/panel.log" | tail -20
  exit 1
fi
ok "面板窗口出现（win=$WIN pid=$PANEL_PID）"
read -r WW WH < <(win_size "$WIN")
WNAME=$(xdotool getwindowname "$WIN" 2>/dev/null)
case "$WNAME" in
  *远程控制服务*) ok "窗口标题 = 远程控制服务" ;;
  *) bad "窗口标题不对：${WNAME:-<空>}" ;;
esac
SCALE=$(awk -v w="${WW:-0}" -v l="${LW:-660}" 'BEGIN {if (l > 0) printf "%.4f", w / l; else print "1"}')
if awk -v s="$SCALE" 'BEGIN {exit !(s > 0.98 && s < 1.02)}'; then
  ok "窗口尺寸 ${WW}x${WH} 与布局 ${LW}x${LH} 一致（DPI=1）"
else
  bad "窗口尺寸 ${WW}x${WH} 与布局 ${LW}x${LH} 不一致（scale=$SCALE，DPI 不是 1？）"
fi
sleep 1
shot_assert panel_start "启动画面非纯色/非黑屏"
if wait_until 5 "监督器 IPC $IPC_PORT" port_open "$IPC_PORT"; then
  ok "监督器 IPC $IPC_PORT 已就绪"
else
  bad "监督器 IPC $IPC_PORT 连不上"
fi
if host_started; then ok "面板启动后自动拉起 host（pid=$(host_pids | head -1)）"; fi

# ================= 3) 服务启停 =================
say "3/11 服务启停（host 进程 + 端口 + 监督器 status）"
PPM_PAUSED=""
PPM_RUNNING=""
if port_open "$PANEL_PORT"; then
  click_control btn_toggle
  if wait_until 8 "host 退出" host_stopped && wait_until 5 "端口关闭" port_closed "$PANEL_PORT"; then
    ok "点主开关后服务暂停（host 退出、端口关闭）"
  else
    bad "点「暂停服务」后 host/端口没停"
  fi
else
  echo "   面板启动时服务已是暂停状态，直接开始测启动"
fi
val=$(ipc_get "$IPC_PORT" service_enabled)
if [ "$val" = "false" ]; then ok "监督器 status：service_enabled=false（暂停）"; else bad "暂停后 service_enabled=${val:-<空>}"; fi
PPM_PAUSED=$(shot paused)
if [ -n "$PPM_PAUSED" ]; then ok "暂停态截图（paused.png）"; else bad "暂停态截图失败"; fi

click_control btn_toggle
if wait_until 8 "host 进程出现" host_started; then
  ok "点主开关后 host 进程出现（pid=$(host_pids | head -1)）"
else
  bad "点「启动服务」后 host 进程没出现"
fi
if wait_until 5 "端口 $PANEL_PORT 监听" port_open "$PANEL_PORT"; then
  ok "端口 $PANEL_PORT 已监听"
else
  bad "host 没监听端口 $PANEL_PORT"
fi
val=$(ipc_get "$IPC_PORT" service_enabled)
if [ "$val" = "true" ]; then ok "监督器 status：service_enabled=true（运行）"; else bad "启动后 service_enabled=${val:-<空>}"; fi
HOST_CMD=$(pgrep -af -- "$HOST_BIN" 2>/dev/null | head -1)
case "$HOST_CMD" in
  *"--listen 127.0.0.1:$PANEL_PORT"*) ok "直接拉起模式的 host 参数正确（--listen 127.0.0.1:$PANEL_PORT）" ;;
  *) bad "host 参数不对：${HOST_CMD:-<没找到进程>}" ;;
esac
sleep 1
PPM_RUNNING=$(shot running)
if [ -n "$PPM_RUNNING" ]; then ok "运行态截图（running.png）"; else bad "运行态截图失败"; fi
if [ -n "$PPM_PAUSED" ] && [ -n "$PPM_RUNNING" ]; then
  assert_state_diff "$PPM_PAUSED" "$PPM_RUNNING" "状态区随启停在变化（像素差异断言）"
fi

# ================= 4) 重启服务 =================
say "4/11 重启服务（PID 变化、服务保持）"
OLD_PID=$(host_pids | head -1)
click_control btn_restart
NEW_PID=""
for ((i = 0; i < 80; i++)); do
  NEW_PID=$(host_pids | head -1)
  if [ -n "$NEW_PID" ] && [ "$NEW_PID" != "$OLD_PID" ]; then break; fi
  sleep 0.1
done
if [ -n "$NEW_PID" ] && [ "$NEW_PID" != "$OLD_PID" ]; then
  ok "重启后 host PID 变化（$OLD_PID → $NEW_PID）"
else
  bad "点「重启服务」后 host PID 没变（old=$OLD_PID new=${NEW_PID:-<无>}）"
fi
if wait_until 5 "端口恢复监听" port_open "$PANEL_PORT"; then
  ok "重启后服务仍在跑（端口监听）"
else
  bad "重启后端口没恢复"
fi

# ================= 5) 远程视口 =================
say "5/11 远程视口（lrc-client-linux）"
VIEWER_PID=""
click_control addr_input
xdotool key --clearmodifiers ctrl+a 2>/dev/null
xdotool key --clearmodifiers BackSpace 2>/dev/null
xdotool type --delay 15 "$PANEL_ADDR"
sleep 0.4
click_control btn_viewer
if wait_until 8 "视口进程出现" viewer_started; then
  VIEWER_PID=$(viewer_pids | head -1)
  ok "视口进程出现（pid=$VIEWER_PID）"
  VWIN=$(wait_win_name "lrc viewer" 6) || true
  if [ -n "$VWIN" ]; then
    ok "视口窗口出现（win=$VWIN）"
    shot_assert viewer "视口画面非纯色/非黑屏" "$VWIN"
  else
    bad "视口窗口没有出现"
  fi
else
  bad "点「打开远程画面」后 lrc-client-linux 进程没出现"
fi
click_control btn_viewer
if wait_until 6 "视口进程退出" viewer_stopped; then
  ok "再点「关闭远程画面」后进程退出"
else
  bad "关闭远程画面后进程仍在"
fi
if [ -n "$VIEWER_PID" ]; then
  sleep 0.5
  LEFT_WIN=$(xdotool search --onlyvisible --name "lrc viewer" 2>/dev/null | wc -l | tr -d " ")
  if [ "$LEFT_WIN" = 0 ]; then ok "视口窗口已关闭"; else bad "视口窗口残留 $LEFT_WIN 个"; fi
fi
VIEWER_PID=""

# ================= 6) 单实例 =================
say "6/11 单实例（重复启动只唤窗口）"
T0=$(date +%s%N)
timeout 3 "${PANEL_ENV[@]}" "$PANEL_BIN" --legacy >"$WORK/panel-second.log" 2>&1
SECOND_RC=$?
T1=$(date +%s%N)
DT_MS=$(( (T1 - T0) / 1000000 ))
if [ "$SECOND_RC" = 0 ] && [ "$DT_MS" -le 1500 ]; then
  ok "第二个实例 ${DT_MS}ms 内退出码 0"
else
  bad "第二个实例 rc=$SECOND_RC 用时 ${DT_MS}ms（应 0 且 <=1500ms）"
fi
CNT=$(panel_count)
if [ "$CNT" = 1 ]; then ok "面板进程仍只有 1 个"; else bad "面板进程数=$CNT（应 1）"; fi
WIN=$(find_panel_win)
if [ -n "$WIN" ]; then ok "窗口仍在（win=$WIN）"; else bad "窗口不见了"; fi
shot_assert single_instance "单实例后画面正常"

# ================= 7) 关窗缩后台 =================
say "7/11 关窗缩后台 + 再次启动唤回"
if python3 "$WM_DELETE" "$DISPLAY_ID" "$WIN"; then ok "已发送 WM_DELETE_WINDOW（模拟点关闭按钮）"; else bad "发送 WM_DELETE_WINDOW 失败"; fi
sleep 1
if pid_alive "$PANEL_PID"; then ok "关窗后面板进程仍存活"; else bad "关窗后面板进程退出了"; fi
if no_visible_win "$PANEL_PID"; then ok "窗口已隐藏（缩后台）"; else bad "关窗后窗口仍可见"; fi
sleep 1
if port_open "$PANEL_PORT"; then ok "关窗后服务仍在跑（端口仍监听）"; else bad "关窗后服务停了"; fi
timeout 3 "${PANEL_ENV[@]}" "$PANEL_BIN" --legacy >"$WORK/panel-wake.log" 2>&1
WAKE_RC=$?
if [ "$WAKE_RC" = 0 ]; then ok "再次启动唤回（退出码 0）"; else bad "再次启动 rc=$WAKE_RC"; fi
WIN=$(wait_win "$PANEL_PID" 5) || true
if [ -n "$WIN" ]; then ok "窗口已重新出现（win=$WIN）"; else bad "窗口没有重新出现"; fi
shot_assert wake "唤回后画面正常"

# ================= 8) 开机自启 =================
say "8/11 开机自启复选框"
AUTO_FILE="$CFG_HOME/autostart/lrc-panel-linux.desktop"
if [ -e "$AUTO_FILE" ]; then bad "初始就有自启文件 $AUTO_FILE"; else ok "初始未登记自启"; fi
click_control chk_autostart
if wait_until 3 "自启文件出现" file_exists "$AUTO_FILE"; then ok "勾选后自启文件出现"; else bad "勾选后没写自启文件"; fi
if [ -e "$AUTO_FILE" ] && grep -qF "$PANEL_BIN" "$AUTO_FILE"; then
  ok "自启文件指向面板路径（$PANEL_BIN）"
else
  bad "自启文件内容不对"
fi
click_control chk_autostart
if wait_until 3 "自启文件删除" file_missing "$AUTO_FILE"; then ok "取消勾选后自启文件删除"; else bad "取消后自启文件还在"; fi

# ================= 9) 退出清理 =================
say "9/11 退出清理"
SOCK="$RUNTIME_DIR/lrc-panel-$(id -un).sock"
click_control btn_quit
if wait_until 8 "面板进程退出" pid_gone "$PANEL_PID"; then ok "点「退出」后面板进程退出"; else bad "面板进程没退出"; fi
if wait_until 8 "host 进程退出" host_stopped; then ok "被控端 host 进程退出"; else bad "host 进程还在"; fi
if wait_until 5 "端口关闭" port_closed "$PANEL_PORT"; then ok "端口 $PANEL_PORT 已关闭"; else bad "端口仍监听"; fi
if [ -e "$SOCK" ]; then bad "单实例 socket 未清理：$SOCK"; else ok "单实例 socket 已清理"; fi
PANEL_PID=""

# ================= 10) --hidden =================
say "10/11 --hidden 启动 + 单实例唤回"
"${PANEL_ENV[@]}" "$PANEL_BIN" --legacy --hidden >"$WORK/panel-hidden.log" 2>&1 &
PANEL_PID=$!
PANEL2_PID=$PANEL_PID
sleep 2
if pid_alive "$PANEL_PID"; then ok "--hidden 启动后进程存活（pid=$PANEL_PID）"; else bad "--hidden 启动后进程退出了"; fi
if no_visible_win "$PANEL_PID"; then ok "--hidden 启动不显示窗口"; else bad "--hidden 仍有可见窗口"; fi
timeout 3 "${PANEL_ENV[@]}" "$PANEL_BIN" --legacy >"$WORK/panel-show.log" 2>&1
SHOW_RC=$?
if [ "$SHOW_RC" = 0 ]; then ok "再启动一个面板（唤回）退出码 0"; else bad "再启动面板 rc=$SHOW_RC"; fi
WIN=$(wait_win "$PANEL_PID" 5) || true
if [ -n "$WIN" ]; then ok "隐藏的窗口被唤回（win=$WIN）"; else bad "窗口没有被唤回"; fi
shot_assert hidden_wake "唤回后画面正常"
click_control btn_quit
if wait_until 8 "面板进程退出" pid_gone "$PANEL_PID"; then ok "退出后面板进程结束"; else bad "面板进程还在"; fi
if wait_until 5 "端口关闭" port_closed "$PANEL_PORT"; then ok "端口已关闭"; else bad "端口仍监听"; fi
if [ -e "$SOCK" ]; then bad "socket 未清理"; else ok "socket 已清理"; fi
PANEL_PID=""
PANEL2_PID=""

# ================= 11) systemd 只读冒烟 =================
say "11/11 systemd 托管模式只读冒烟（不动现有服务）"
UNIT_FILE="$REAL_HOME/.config/systemd/user/lrc-host-linux.service"
if [ ! -f "$UNIT_FILE" ]; then
  skip "没有 $UNIT_FILE，跳过"
elif ! have systemctl; then
  skip "没有 systemctl，跳过"
else
  ACT0=$("${SYSTEMCTL_ENV[@]}" systemctl --user --no-legend is-active lrc-host-linux 2>"$WORK/systemctl-act0.err")
  ACT_RC=$?
  if [ "$ACT0" != "active" ] && [ "$ACT0" != "inactive" ] && [ "$ACT0" != "failed" ]; then
    bad "systemctl --user 查询失败（rc=$ACT_RC，输出：${ACT0:-<空>}）：$(head -1 "$WORK/systemctl-act0.err") —— 这是环境问题，不是服务未运行"
  elif [ "$ACT0" != "active" ]; then
    skip "现有 lrc-host-linux 服务不是 active（$ACT0），跳过"
  else
    N0=$(pgrep -x lrc-host-linux 2>/dev/null | wc -l | tr -d " ")
    MPID0=$("${SYSTEMCTL_ENV[@]}" systemctl --user show lrc-host-linux -p MainPID --value 2>/dev/null)
    HOME2="$WORK/home2"
    CFG2="$HOME2/.config"
    mkdir -p "$CFG2/lrc"
    cat > "$CFG2/lrc/config.txt" <<CFG2EOF
password=$PASSWORD
listen_port=$SYS_PORT
display=:1
monitor=
region=
video=off
video_bitrate=4000000
video_max_fps=30
ssh_host=
ssh_config=
remote_port=17800
systemd_unit=lrc-host-linux
ipc_port=$SYS_IPC_PORT
CFG2EOF
    # 第 11 步：只把 HOME/XDG_CONFIG_HOME 指到临时目录（隔离配置与单实例 socket 之外的东西）；
    # XDG_RUNTIME_DIR 必须用真实值，否则面板内监督器执行 systemctl --user 找不到 user bus，
    # 会误判 unit 不可用并回落 Direct 模式（去 spawn 同目录 host，造成 host 进程数虚增）。
    SOCK_REAL="$REAL_RUNTIME/lrc-panel-$(id -un).sock"
    rm -f "$SOCK_REAL"   # 上一次异常中断留下的死 socket
    SYS_ENV=(env "HOME=$HOME2" "XDG_CONFIG_HOME=$CFG2" "XDG_RUNTIME_DIR=$REAL_RUNTIME" "USER=$(id -un)" "DISPLAY=$DISPLAY_ID" "PATH=$PATH")
    if [ -S "$REAL_RUNTIME/bus" ]; then SYS_ENV+=("DBUS_SESSION_BUS_ADDRESS=unix:path=$REAL_RUNTIME/bus"); fi
    if [ -n "${XAUTHORITY:-}" ]; then SYS_ENV+=("XAUTHORITY=$XAUTHORITY"); fi
    "${SYS_ENV[@]}" "$PANEL_BIN" --legacy >"$WORK/panel-systemd.log" 2>&1 &
    PANEL_PID=$!
    WIN=$(wait_win "$PANEL_PID" 8) || true
    if [ -n "$WIN" ]; then ok "systemd 模式面板窗口出现（win=$WIN）"; else bad "systemd 模式面板窗口没出现"; fi
    if wait_until 5 "监督器 IPC $SYS_IPC_PORT" port_open "$SYS_IPC_PORT"; then
      HOST_RUNNING=$(ipc_get "$SYS_IPC_PORT" host.running)
      SERVICE_ON=$(ipc_get "$SYS_IPC_PORT" service_enabled)
      if [ "$HOST_RUNNING" = "true" ]; then ok "监督器识别 host 在运行（host.running=true）"; else bad "host.running=${HOST_RUNNING:-<空>}"; fi
      if [ "$SERVICE_ON" = "true" ]; then ok "服务处于启用态（service_enabled=true）"; else bad "service_enabled=${SERVICE_ON:-<空>}"; fi
    else
      bad "systemd 模式监督器 IPC $SYS_IPC_PORT 连不上"
    fi
    if grep -q "改为直接拉起 host" "$WORK/panel-systemd.log" 2>/dev/null; then
      bad "面板回落到了 Direct 模式（systemd 单元识别失败，见 panel-systemd.log）"
    else
      ok "面板按 systemd 单元托管（没有回落 Direct）"
    fi
    shot_assert systemd_mode "systemd 模式面板截图"
    N1=$(pgrep -x lrc-host-linux 2>/dev/null | wc -l | tr -d " ")
    if [ "${N0:-0}" = "${N1:-0}" ]; then ok "没有重复拉起 host（pgrep 数量 $N0 → $N1）"; else bad "host 进程数变了（$N0 → $N1）"; fi
    if port_open 7800; then ok "现有 7800 端口仍监听"; else bad "现有 7800 端口没了"; fi
    # 退出面板：systemd 模式退出只退面板，服务由 systemd 守护继续跑
    click_control btn_quit
    if wait_until 8 "systemd 模式面板退出" pid_gone "$PANEL_PID"; then ok "点「退出」后面板进程退出"; else bad "systemd 模式面板没退出"; fi
    PANEL_PID=""
    sleep 1
    ACT1=$("${SYSTEMCTL_ENV[@]}" systemctl --user is-active lrc-host-linux 2>/dev/null)
    if [ "$ACT1" = "active" ]; then ok "退出面板后现有 systemd 服务仍是 active"; else bad "退出面板后服务状态变成 ${ACT1:-<空>}（查询环境与上面一致）"; fi
    MPID1=$("${SYSTEMCTL_ENV[@]}" systemctl --user show lrc-host-linux -p MainPID --value 2>/dev/null)
    if [ -n "$MPID0" ] && [ "$MPID0" = "$MPID1" ]; then ok "现有服务 MainPID 未变（$MPID0）"; else bad "现有服务 MainPID 变了（$MPID0 → $MPID1）"; fi
    if port_open 7800; then ok "退出后面板后 7800 端口仍监听"; else bad "退出后 7800 端口没了"; fi
    N2=$(pgrep -x lrc-host-linux 2>/dev/null | wc -l | tr -d " ")
    if [ "${N0:-0}" = "${N2:-0}" ]; then ok "退出面板后 host 进程数不变（$N0 → $N2）"; else bad "退出后面板后 host 进程数变了（$N0 → $N2）"; fi
    if [ -e "$SOCK_REAL" ]; then bad "退出后单实例 socket 未清理：$SOCK_REAL"; rm -f "$SOCK_REAL"; else ok "单实例 socket 已清理（$SOCK_REAL）"; fi
  fi
fi

# ================= 汇总 =================
say "汇总"
ELAPSED=$(( $(date +%s) - START_TS ))
echo "  PASS=$PASS_COUNT  FAIL=$FAIL_COUNT  SKIP=$SKIP_COUNT  用时 ${ELAPSED}s"
echo "  截图：$SHOT_DIR/*.png"
if [ "$FAIL_COUNT" = 0 ]; then
  echo "结果：全部通过"
  exit 0
else
  echo "结果：$FAIL_COUNT 项失败"
  exit 1
fi


