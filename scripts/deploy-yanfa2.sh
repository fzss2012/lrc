#!/usr/bin/env bash
# 在 yanfa2 上从 git 工作树构建并部署 lrc-host-linux（LRC-011）。
#
# 用法（在 yanfa2 的仓库工作树内或任意目录执行）：
#   scripts/deploy-yanfa2.sh [--ref <commit|branch|tag>] [--repo <dir>] [--repro]
#                           [--no-build] [--no-restart] [--yes] [--dry-run]
#   scripts/deploy-yanfa2.sh --rollback [<bak 文件>] [--no-restart]
#
# 默认行为：
#   1. git fetch origin；checkout 到 origin/feat/linux-v2（或 --ref 指定的提交）
#   2. cargo build --release -p lrc-linux --bin lrc-host-linux
#   3. 备份 ~/lrc/bin/lrc-host-linux.real 为 .bak-YYYYmmdd-HHMMSS
#   4. install 新二进制 → 重启面板（managed host 随之重启）
#   5. 打印并追加记录：commit / dirty / 构建时间 / sha256
#
# 依赖：bash、git、cargo（~/.cargo/bin）、systemctl --user。仅部署 .real，包装脚本不动。
set -euo pipefail

REPO="${LRC_REPO:-$HOME/lrc-build}"
BIN_DIR="${LRC_BIN_DIR:-$HOME/lrc/bin}"
TARGET="$BIN_DIR/lrc-host-linux.real"
WRAPPER="$BIN_DIR/lrc-host-linux"
UNIT="app-lrc\x2dpanel\x2dlinux@autostart.service"
DEFAULT_REF="origin/feat/linux-v2"
REF="$DEFAULT_REF"
DO_BUILD=1
DO_RESTART=1
ASSUME_YES=0
DRY_RUN=0
REPRO=0
DO_ROLLBACK=0
ROLLBACK=""

log() { printf "[deploy] %s\n" "$*"; }
die() { printf "[deploy] 错误：%s\n" "$*" >&2; exit 1; }
run() {
    if [ "$DRY_RUN" -eq 1 ]; then printf "[dry-run] %s\n" "$*"; else "$@"; fi
}

usage() { sed -n '2,18p' "$0" | sed 's/^# {0,1}//'; exit 0; }

while [ $# -gt 0 ]; do
    case "$1" in
        --ref) REF="${2:?--ref 需要参数}"; shift 2 ;;
        --repo) REPO="${2:?--repo 需要参数}"; shift 2 ;;
        --no-build) DO_BUILD=0; shift ;;
        --no-restart) DO_RESTART=0; shift ;;
        --repro) REPRO=1; shift ;;
        --yes|-y) ASSUME_YES=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        --rollback) DO_ROLLBACK=1; shift ;;
        -h|--help) usage ;;
        *) die "未知参数：$1（--help 查看用法）" ;;
    esac
done

[ -d "$REPO" ] || die "找不到源码工作树 $REPO（先按 docs/YANFA2.md §5 建 git 工作树）"
[ -d "$BIN_DIR" ] || die "找不到二进制目录 $BIN_DIR"
[ -x "$WRAPPER" ] || die "找不到包装脚本 $WRAPPER（不要部署到错误目录）"

# 这台机器 shell 里配了无效的 http_proxy，会把 cargo 拉包全拦死。
unset http_proxy https_proxy all_proxy no_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY
export PATH="$HOME/.cargo/bin:$PATH"

sha256_of() { sha256sum "$1" 2>/dev/null | awk '{print $1}'; }

restart_panel() {
    [ "$DO_RESTART" -eq 1 ] || { log "跳过重启（--no-restart）"; return 0; }
    log "重启面板（连带重启 managed host）：$UNIT"
    run systemctl --user restart "$UNIT"
    if [ "$DRY_RUN" -eq 0 ]; then
        sleep 2
        systemctl --user is-active --quiet "$UNIT" && log "面板状态：active" || log "警告：面板未处于 active，请手动检查"
    fi
}

if [ "$DO_ROLLBACK" -eq 1 ]; then
    # --rollback 后可跟一个备份文件名；不跟则取最新的 .bak-*。
    if [ -z "$ROLLBACK" ] && [ $# -gt 0 ]; then ROLLBACK="$1"; fi
    if [ -n "$ROLLBACK" ]; then
        BAK="$ROLLBACK"
    else
        BAK="$(ls -1t "$BIN_DIR"/lrc-host-linux.real.bak-* 2>/dev/null | head -n1 || true)"
    fi
    [ -n "$BAK" ] && [ -f "$BAK" ] || die "没有可回滚的备份（$BIN_DIR/lrc-host-linux.real.bak-*）"
    log "回滚到 $BAK（sha256=$(sha256_of "$BAK")）"
    if [ "$ASSUME_YES" -eq 0 ] && [ "$DRY_RUN" -eq 0 ]; then
        printf "确认回滚？[y/N] "; read -r ans; case "$ans" in y|Y) ;; *) die "已取消" ;; esac
    fi
    run cp -a "$BAK" "$TARGET"
    restart_panel
    exit 0
fi

log "源码目录：$REPO"
git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1 || die "$REPO 不是 git 工作树"

if [ "$DO_BUILD" -eq 1 ]; then
    if [ -n "$(git -C "$REPO" status --porcelain --untracked-files=no)" ] && [ "$ASSUME_YES" -eq 0 ]; then
        die "工作树有未提交修改；先提交/清理，或确认后加 --yes（会用远端 ref 强制覆盖）"
    fi
    log "git fetch origin"
    run git -C "$REPO" fetch --prune origin
    log "checkout --force --detach $REF"
    run git -C "$REPO" checkout --force --detach "$REF"
    COMMIT="$(git -C "$REPO" rev-parse HEAD)"
    DIRTY="$(git -C "$REPO" status --porcelain --untracked-files=no | wc -l | tr -d " ")"
    [ "$DIRTY" = "0" ] || die "checkout 后工作树仍不干净（$DIRTY 个文件）"
    log "构建：cargo build --release -p lrc-linux --bin lrc-host-linux"
    if [ "$REPRO" -eq 1 ]; then
        export SOURCE_DATE_EPOCH="$(git -C "$REPO" show -s --format=%ct HEAD)"
        log "可复现模式：SOURCE_DATE_EPOCH=$SOURCE_DATE_EPOCH（来自 commit 时间）"
    fi
        # 显式 --manifest-path：脚本允许在任意目录执行；若依赖调用者 cwd，cargo 会选中
        # 调用目录的 workspace，实际编译的就不是 $REPO 的源码（LRC-011 追溯会失真）。
        run env CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target}" \
            cargo build --manifest-path "$REPO/Cargo.toml" --release -p lrc-linux --bin lrc-host-linux
else
    COMMIT="$(git -C "$REPO" rev-parse HEAD)"
    DIRTY="?"
    log "跳过构建（--no-build），直接部署现有 target/release/lrc-host-linux"
fi

NEW="$REPO/target/release/lrc-host-linux"
[ -f "$NEW" ] || die "构建产物不存在：$NEW"
NEW_SHA="$(sha256_of "$NEW")"
[ -n "$NEW_SHA" ] || die "无法计算 sha256：$NEW"

if [ -f "$TARGET" ]; then
    CUR_SHA="$(sha256_of "$TARGET")"
else
    CUR_SHA="(none)"
fi
log "新二进制：$NEW sha256=$NEW_SHA"
log "当前部署：$TARGET sha256=$CUR_SHA"

if [ "$ASSUME_YES" -eq 0 ] && [ "$DRY_RUN" -eq 0 ]; then
    printf "部署到 %s 并重启面板？[y/N] " "$TARGET"; read -r ans
    case "$ans" in y|Y) ;; *) die "已取消" ;; esac
fi

STAMP="$(date +%Y%m%d-%H%M%S)"
BAK="$TARGET.bak-$STAMP"
if [ -f "$TARGET" ]; then
    run cp -a "$TARGET" "$BAK"
    [ "$DRY_RUN" -eq 1 ] || log "已备份：$BAK"
fi

run install -m 755 "$NEW" "$TARGET"
DEPLOYED_SHA="$(sha256_of "$TARGET" 2>/dev/null || true)"
if [ "$DRY_RUN" -eq 0 ] && [ "$DEPLOYED_SHA" != "$NEW_SHA" ]; then
    die "安装后 sha256 不一致：$DEPLOYED_SHA != $NEW_SHA"
fi

BUILD_TIME="$(strings "$NEW" 2>/dev/null | grep -oE "20[0-9]{2}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z" | head -n1 || true)"
LOG_FILE="$BIN_DIR/deploy.log"
if [ "$DRY_RUN" -eq 0 ]; then
    printf "%s commit=%s dirty=%s sha256=%s built=%s ref=%s\n" \
        "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$COMMIT" "$DIRTY" "$NEW_SHA" "${BUILD_TIME:-?}" "$REF" >> "$LOG_FILE"
    log "已记录部署流水：$LOG_FILE"
fi

restart_panel

if [ "$DRY_RUN" -eq 1 ]; then
    log "dry-run 完成（未改动 $TARGET）"
else
    log "部署完成：commit=$COMMIT dirty=$DIRTY sha256=$NEW_SHA"
    log "回滚：$0 --rollback $BAK"
fi
