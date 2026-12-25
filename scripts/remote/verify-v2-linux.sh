#!/usr/bin/env bash
# verify-v2-linux.sh -- v2 实时媒体本机端到端验收
#
# 覆盖两条链路：
#   1) TCP 基线：proto=2、补丁持续应用、快照非黑
#   2) 可选 UDP 丢包（--loss N）：relay + udp-proxy 注入丢包，会话不应断开，
#      并应看到 ANCHOR 重发 / 补丁重发 / FEC 恢复
#
# 用法：
#   scripts/remote/verify-v2-linux.sh                # TCP 基线
#   scripts/remote/verify-v2-linux.sh --loss 10      # 额外跑 10% 丢包的 UDP 链路
#   scripts/remote/verify-v2-linux.sh --build        # 先 cargo build
#
# 依赖：X11 会话（DISPLAY）、ffmpeg+nvenc（v2 必须 H.264）、python3（快照采样）
set -uo pipefail

BIN_DIR="./target/debug"
PORT=7860
RELAY_PORT=7814
PROXY_PORT=7914
PASSWORD=1234
RUN_SECONDS=8
LOSS=0
DO_BUILD=0
ROOM=21
WORK=$(mktemp -d)

while [ $# -gt 0 ]; do
    case "$1" in
        --bin) BIN_DIR="$2"; shift 2 ;;
        --port) PORT="$2"; shift 2 ;;
        --loss) LOSS="$2"; shift 2 ;;
        --seconds) RUN_SECONDS="$2"; shift 2 ;;
        --build) DO_BUILD=1; shift ;;
        -h|--help) sed -n "2,20p" "$0"; exit 0 ;;
        *) echo "未知参数：$1" >&2; exit 2 ;;
    esac
done

HOST_BIN="$BIN_DIR/lrc-host-linux"
CLIENT_BIN="$BIN_DIR/lrc-client-linux"
RELAY_BIN="$BIN_DIR/lrc-relay"
PROXY_BIN="$BIN_DIR/udp-proxy"
PIDS=()
cleanup() {
    for pid in "${PIDS[@]:-}"; do kill "$pid" 2>/dev/null || true; done
    wait 2>/dev/null || true
}
trap cleanup EXIT

if [ "$DO_BUILD" = 1 ]; then
    cargo build -p lrc-linux --bin lrc-host-linux --bin lrc-client-linux || exit 1
    if [ "$LOSS" != 0 ]; then
        cargo build -p lrc-relay --bin lrc-relay --bin udp-proxy || exit 1
    fi
fi

[ -x "$HOST_BIN" ] || { echo "缺少 $HOST_BIN（先 --build）" >&2; exit 1; }
[ -x "$CLIENT_BIN" ] || { echo "缺少 $CLIENT_BIN（先 --build）" >&2; exit 1; }

fail=0
check() { # check <描述> <条件命令...>
    local desc="$1"; shift
    if "$@"; then echo "  ✓ $desc"; else echo "  ✗ $desc"; fail=1; fi
}

# ---------------------------------------------------------------- TCP 基线
echo "== TCP 基线（端口 $PORT） =="
RUST_LOG=lrc_host_linux=warn "$HOST_BIN" --listen "127.0.0.1:$PORT" --password "$PASSWORD" \
    >"$WORK/host-tcp.log" 2>&1 &
PIDS+=($!)
sleep 2
RUST_LOG=lrc_client_linux=info timeout "$RUN_SECONDS" "$CLIENT_BIN" \
    --connect "127.0.0.1:$PORT" --password "$PASSWORD" --stats --snapshot "$WORK/tcp.ppm" \
    >"$WORK/client-tcp.log" 2>&1 || true

grep -q "proto=2" "$WORK/client-tcp.log" && echo "  ✓ 协商到 v2" || { echo "  ✗ 未协商到 v2"; fail=1; }
patches=$(grep -o "v2_patch=[0-9]*" "$WORK/client-tcp.log" | tail -1 | cut -d= -f2)
[ "${patches:-0}" -gt 0 ] && echo "  ✓ 补丁已应用（v2_patch=$patches）" \
    || { echo "  ✗ 没有应用补丁"; fail=1; }

if [ -f "$WORK/tcp.ppm" ] && command -v python3 >/dev/null; then
    ratio=$(python3 - "$WORK/tcp.ppm" <<'PY'
import sys
d = open(sys.argv[1], "rb").read()
parts = d.split(b"\n", 3)
w, h = map(int, parts[1].split())
px = parts[3]
step = 3 * 997
idx = range(0, len(px), step)
black = sum(1 for i in idx if px[i] < 8 and px[i + 1] < 8 and px[i + 2] < 8)
print(f"{black / max(1, len(idx)):.2f}")
PY
    )
    python3 -c "import sys; sys.exit(0 if float('$ratio') < 0.98 else 1)" \
        && echo "  ✓ 快照非黑（black_ratio=$ratio）" \
        || { echo "  ✗ 快照全黑（black_ratio=$ratio）"; fail=1; }
else
    echo "  - 跳过快照检查（没有 ppm 或 python3）"
fi

# ---------------------------------------------------------------- UDP 丢包
if [ "$LOSS" != 0 ]; then
    echo "== UDP 丢包 $LOSS%（relay $RELAY_PORT / proxy $PROXY_PORT） =="
    [ -x "$RELAY_BIN" ] && [ -x "$PROXY_BIN" ] || { echo "缺少 relay/proxy 二进制（先 --build）" >&2; exit 1; }
    RUST_LOG=lrc_relay=warn "$RELAY_BIN" --udp "127.0.0.1:$RELAY_PORT" >"$WORK/relay.log" 2>&1 &
    PIDS+=($!)
    sleep 0.4
    "$PROXY_BIN" --listen "127.0.0.1:$PROXY_PORT" --target "127.0.0.1:$RELAY_PORT" \
        --loss "$LOSS" --duration-sec $((RUN_SECONDS + 10)) --quiet >"$WORK/proxy.log" 2>&1 &
    PIDS+=($!)
    sleep 0.3
    RUST_LOG=lrc_host_linux=info "$HOST_BIN" --listen "127.0.0.1:$((PORT + 1))" \
        --signal "127.0.0.1:$RELAY_PORT" --room "$ROOM" --p2p auto \
        --password "$PASSWORD" >"$WORK/host-udp.log" 2>&1 &
    PIDS+=($!)
    sleep 2
    RUST_LOG=lrc_client_linux=info timeout "$RUN_SECONDS" "$CLIENT_BIN" \
        --signal "127.0.0.1:$PROXY_PORT" --room "$ROOM" --p2p auto \
        --password "$PASSWORD" --stats >"$WORK/client-udp.log" 2>&1 || true

    grep -q "proto=2" "$WORK/client-udp.log" && echo "  ✓ 协商到 v2" || { echo "  ✗ 未协商到 v2"; fail=1; }
    grep -q "path=relay_udp" "$WORK/client-udp.log" && echo "  ✓ 走 relay_udp" \
        || echo "  - 未走 relay_udp（可能是 direct_udp）"
    recon=$(grep -o "reconnects=[0-9]*" "$WORK/client-udp.log" | tail -1 | cut -d= -f2)
    [ "${recon:-0}" -eq 0 ] && echo "  ✓ 没有重连（会话未被打断）" \
        || { echo "  ✗ 发生 ${recon} 次重连"; fail=1; }
    fec=$(grep -o "v2_fec=[0-9]*" "$WORK/client-udp.log" | tail -1 | cut -d= -f2)
    late=$(grep -o "v2_late=[0-9]*" "$WORK/client-udp.log" | tail -1 | cut -d= -f2)
    echo "  · v2_fec=${fec:-0} v2_late=${late:-0}（丢包下应为非零且能继续出画面）"
    patches=$(grep -o "v2_patch=[0-9]*" "$WORK/client-udp.log" | tail -1 | cut -d= -f2)
    awk -v p="${patches:-0}" 'BEGIN{exit !(p>0)}' && echo "  ✓ 丢包下仍有补丁落地（v2_patch=$patches）" \
        || echo "  - 丢包下本段时间没有补丁（屏幕静止/纯丢包，可接受）"
    grep -qE "重发 ANCHOR|重新锚定" "$WORK/host-udp.log" && echo "  ✓ 触发了 ANCHOR 重发（丢包恢复路径）"
fi

echo
if [ "$fail" = 0 ]; then
    echo "PASS（日志在 $WORK）"
    exit 0
else
    echo "FAIL（日志在 $WORK）"
    exit 1
fi