#!/usr/bin/env bash
# verify-linux-client.sh -- Linux 控制端（lrc-client-linux）验收
#
# 在本机跑完整链路：lrc-host-linux 采一块屏 → lrc-client-linux 连上并出画面。
# 断言：
#   1) 客户端拿到帧、回了 ack、渲染耗时可见
#   2) 快照不是全黑（脏区渲染没漏块/留缝）
#   3) 杀掉客户端后 host 单核占用 < 5%，且还能接下一个客户端
#      —— 直接回归"TCP 断开后 host 空转、再也不 accept"的缺陷
#
# 用法：
#   scripts/remote/verify-linux-client.sh                    # 默认 ./target/release
#   scripts/remote/verify-linux-client.sh --bin /tmp/lrc-target/release
#   scripts/remote/verify-linux-client.sh --monitor HDMI-0 --seconds 10
#   scripts/remote/verify-linux-client.sh --build            # 先 cargo build --release
#
# 依赖：X11 会话（DISPLAY/XAUTHORITY）、可选 python3（像素抽样）。
set -uo pipefail

BIN_DIR="./target/release"
DISPLAY_ID="${DISPLAY:-:1}"
XAUTH="${XAUTHORITY:-/run/user/$(id -u)/gdm/Xauthority}"
MONITOR=""
PORT=7811
PASSWORD=1234
RUN_SECONDS=8
WIDTH=1280
HEIGHT=720
DO_BUILD=0
WORK=$(mktemp -d)
HOST_PID=""
CLIENT_PID=""
FAILED=0

usage() { sed -n "2,20p" "$0" | sed "s/^# \?//"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --bin) BIN_DIR=$2; shift 2;;
    --display) DISPLAY_ID=$2; shift 2;;
    --xauthority) XAUTH=$2; shift 2;;
    --monitor) MONITOR=$2; shift 2;;
    --port) PORT=$2; shift 2;;
    --password) PASSWORD=$2; shift 2;;
    --seconds) RUN_SECONDS=$2; shift 2;;
    --width) WIDTH=$2; shift 2;;
    --height) HEIGHT=$2; shift 2;;
    --build) DO_BUILD=1; shift;;
    -h|--help) usage; exit 0;;
    *) echo "未知参数 $1"; usage; exit 2;;
  esac
done

cleanup() {
  [ -n "$CLIENT_PID" ] && kill -9 "$CLIENT_PID" 2>/dev/null
  [ -n "$HOST_PID" ] && kill -9 "$HOST_PID" 2>/dev/null
  wait 2>/dev/null
}
trap cleanup EXIT

say() { printf "%s\n" "$*"; }
ok()  { printf "[PASS] %s\n" "$*"; }
bad() { printf "[FAIL] %s\n" "$*"; FAILED=1; }

HZ=$(getconf CLK_TCK 2>/dev/null || echo 100)
cpu_ticks() { awk "{print \$14+\$15}" "/proc/$1/stat" 2>/dev/null || echo 0; }

export DISPLAY="$DISPLAY_ID"
[ -f "$XAUTH" ] && export XAUTHORITY="$XAUTH"

if [ "$DO_BUILD" = 1 ]; then
  say "== 构建（release）=="
  cargo build --release -p lrc-linux || { bad "构建失败"; exit 1; }
  BIN_DIR=./target/release
fi

HOST_BIN="$BIN_DIR/lrc-host-linux"
CLIENT_BIN="$BIN_DIR/lrc-client-linux"
[ -x "$HOST_BIN" ]   || { bad "找不到 $HOST_BIN（先 --build 或给 --bin）"; exit 1; }
[ -x "$CLIENT_BIN" ] || { bad "找不到 $CLIENT_BIN"; exit 1; }

say "== 环境：DISPLAY=$DISPLAY xauth=${XAUTHORITY:-<无>} 监听 127.0.0.1:$PORT =="
if command -v xdpyinfo >/dev/null 2>&1 && ! xdpyinfo >/dev/null 2>&1; then
  bad "X 连不上（检查 DISPLAY/XAUTHORITY）"; exit 1
fi
if command -v ss >/dev/null 2>&1 && ss -ltn 2>/dev/null | grep -q ":$PORT "; then
  bad "端口 $PORT 已被占用（先停掉旧的 lrc-host-linux）"; exit 1
fi

HOST_ARGS=(--password "$PASSWORD" --listen "127.0.0.1:$PORT" --stats)
[ -n "$MONITOR" ] && HOST_ARGS+=(--monitor "$MONITOR")
say "== 起被控端：${HOST_ARGS[*]} =="
"$HOST_BIN" "${HOST_ARGS[@]}" > "$WORK/host.log" 2>&1 &
HOST_PID=$!
for _ in $(seq 1 50); do
  grep -q "等待 TCP 客户端连接" "$WORK/host.log" 2>/dev/null && break
  sleep 0.1
done
grep -q "等待 TCP 客户端连接" "$WORK/host.log" || { bad "host 没起来"; tail -20 "$WORK/host.log"; exit 1; }
ok "host 已监听"

say "== 起控制端：--connect 127.0.0.1:$PORT --width $WIDTH --height $HEIGHT =="
"$CLIENT_BIN" --password "$PASSWORD" --connect "127.0.0.1:$PORT" --stats \
  --width "$WIDTH" --height "$HEIGHT" --snapshot "$WORK/shot.ppm" \
  > "$WORK/client.log" 2>&1 &
CLIENT_PID=$!
sleep "$RUN_SECONDS"

if ! grep -q "^fps=" "$WORK/client.log"; then
  bad "客户端没有输出统计（没连上？）"; tail -20 "$WORK/client.log"; exit 1
fi
say "   最后一次统计：$(grep "^fps=" "$WORK/client.log" | tail -1)"

# 桌面静止时 fps 会掉到 0，所以按"整段会话的峰值"断言
peak() {
  grep "^fps=" "$WORK/client.log" | tr " " "\n" | grep "^$1=" | cut -d= -f2 | sort -g | tail -1
}
FPS=$(peak fps | cut -d. -f1)
ACKS=$(peak acks | cut -d. -f1)
RENDER_MS=$(peak render_ms)
STALLED=$(grep "^fps=" "$WORK/client.log" | tr " " "\n" | grep -c "^stalled=true$")

if [ "${FPS:-0}" -ge 5 ] 2>/dev/null; then ok "帧率峰值 ${FPS} fps"; else bad "帧率过低：${FPS:-无}"; fi
if [ "${ACKS:-0}" -ge 5 ] 2>/dev/null; then ok "已发 ack ${ACKS} 条"; else bad "没有 ack（host 流控会失效）：${ACKS:-无}"; fi
case "$RENDER_MS" in ""|"0.00") bad "render_ms 没有采样";; *) ok "渲染耗时 ${RENDER_MS} ms";; esac
[ "${STALLED:-0}" = "0" ] && ok "未误判失联" || bad "看门狗误报失联"

if [ -s "$WORK/shot.ppm" ] && command -v python3 >/dev/null 2>&1; then
  if python3 "$(dirname "$0")/ppm_black_ratio.py" "$WORK/shot.ppm"; then
    ok "快照不是全黑（脏区渲染没漏块）"
  else
    bad "快照大面积全黑：脏区渲染可能有缝"
  fi
elif [ -s "$WORK/shot.ppm" ]; then
  ok "快照已生成（缺 python3，跳过像素抽样）"
else
  bad "没有生成快照"
fi

say "== 杀掉客户端，检查 host 是否空转 =="
kill -9 "$CLIENT_PID" 2>/dev/null; wait "$CLIENT_PID" 2>/dev/null; CLIENT_PID=""
sleep 1
T0=$(cpu_ticks "$HOST_PID"); sleep 3; T1=$(cpu_ticks "$HOST_PID")
HOST_CPU=$(( (T1 - T0) * 100 / (HZ * 3) ))
if [ "$HOST_CPU" -le 5 ]; then
  ok "断开后 host 单核占用 ${HOST_CPU}%（<5%）"
else
  bad "断开后 host 单核占用 ${HOST_CPU}%：读线程可能在空转"
fi

say "== 再连一次，确认 host 回到了监听 =="
"$CLIENT_BIN" --password "$PASSWORD" --connect "127.0.0.1:$PORT" --stats --width 640 --height 360 \
  > "$WORK/client2.log" 2>&1 &
CLIENT_PID=$!
sleep 5
if grep -q "已连接" "$WORK/client2.log"; then
  ok "重连成功（$(grep -c "^fps=" "$WORK/client2.log") 条统计）"
else
  bad "重连失败：host 可能卡在旧会话里"; tail -5 "$WORK/client2.log"
fi

say ""
say "产物：$WORK（host.log / client.log / client2.log / shot.ppm）"
if [ "$FAILED" = 0 ]; then say "结果：全部通过"; else say "结果：有失败项"; fi
exit "$FAILED"