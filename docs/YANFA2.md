# yanfa2（Linux 被控端）运维手册

> Web 说明更新于 2026-12-25。本文只描述 **yanfa2 这台机器**的实际部署与运维；平台实现（X11 采集、
> XTEST 输入、XFixes 光标）见 [LINUX.md](LINUX.md)，协议见 [../spec/PROTOCOL.md](../spec/PROTOCOL.md)。

## 1. 这台机器是什么

| 项 | 值 |
|---|---|
| 角色 | 长期在线的 Linux 被控端（同时也能作为控制端） |
| 系统 | Ubuntu 24.04.4 LTS，内核 6.17，**X11**（Xorg 在 `:1`） |
| 硬件 | 32 核 / 64 GB / RTX 5090 |
| 显示 | 双屏：`DP-1` 1920×1080+0+0（primary）、`HDMI-0` 1920×1080+1920+0；X root = **3840×1080** |
| 对外方式 | **账号模式**（个人目录 + managed host），不是密码模式 |
| 入口 | TCP 服务仅绑定回环，浏览器可经 SSH 转发访问。账号连接通过 UDP 直连或中继 |

日常连接方式：Windows 上打开 `lrc-panel`，在设备列表里选中 `yanfa2` → 连接。
面板会向目录申请授权，再用 `--managed` 拉起 `lrc-client.exe` 连上这台机器。

## 2. 进程与服务拓扑

```
~/.config/autostart/lrc-panel-linux.desktop
        │  （systemd-xdg-autostart-generator 生成用户单元）
        ▼
app-lrc\x2dpanel\x2dlinux@autostart.service   ← 开机自启，Restart=no
        └── lrc-panel-linux --hidden            ← 常驻面板（Rust）
              ├── /usr/bin/python3 -I -u -c "…GTK…"   ← 内嵌 GTK 界面（仅登录会话需要）
              └── lrc-host-linux --listen 127.0.0.1:7800 --managed …   ← 被控端（按需拉起）
                    └── lrc-host-linux.real         ← 真正的二进制
```

| 组件 | 位置 | 说明 |
|---|---|---|
| 面板（常驻） | `~/lrc/bin/lrc-panel-linux` | 开机自启；登录账号、心跳、管理 host、发起连接 |
| 面板启动单元 | `app-lrc\x2dpanel\x2dlinux@autostart.service` | 由 `~/.config/autostart/lrc-panel-linux.desktop` 生成；`systemctl --user status` 可查 |
| 被控端（managed） | `~/lrc/bin/lrc-host-linux` → `.real` | **按需启动**：面板登录账号且允许被控时才跑 |
| 旧密码模式单元 | `lrc-host-linux.service` | **已 disabled / inactive**；切账号模式后不要启用，否则面板会提示“旧密码服务仍在运行” |
| 图形通道（可选） | `lrc-x11vnc.service` | `127.0.0.1:5900`，本地调试用，不参与 lrc 协议 |
| Web 端独立被控端 | `~/lrc/bin/lrc-host-web` + `lrc-host-web.service` | `127.0.0.1:7810`，仅供「本机密码」入口使用 |
| Web 网关 | `~/lrc/bin/lrc-web` + `lrc-web.service` | `127.0.0.1:8088`，提供账号目录与本机密码两种入口 |

### 2.1 浏览器连接

在本机打开 <http://127.0.0.1:8088/>。Windows 上可先运行以下 PowerShell 命令，再用本地浏览器打开同一地址。

```powershell
ssh -F "$env:USERPROFILE\.ssh\lrc-ssh-config" -N -L 8088:127.0.0.1:8088 yanfa2
```

- **LRC 账号**是默认入口。在目标电脑的面板登录同一账号并允许被控，在浏览器的「我的电脑」中选择目标。网关经 `/ws/account` 接收登录密码，访问 HTTPS 目录并申请授权，再经 UDP 直连或中继连接目标。只信任自己管理的网关。此方式无需 `7810` 或 Windows 反向转发 `17800`。网关和面板使用各自的 systemd 用户服务配置将 LRC UDP 固定到信令网卡，见 [VPN 环境与链路切换](WEB.md#33-vpn-环境与会话内切换)。
- **本机密码**经 `/ws` 和 TCP 连接 `lrc-host-web`，默认显示 `:1` 的 `DP-1`。独立共享密码通过权限为 600 的 `~/.config/lrc/web.env` 提供给该服务。修改后重启 `lrc-host-web`。保留 `--host 127.0.0.1:7810`，不要把密码模式指向账号面板的 `7800`。

`systemctl --user status lrc-web lrc-host-web` 检查服务。`curl -fsS http://127.0.0.1:8088/api/info` 可查看当前入口的 `accountEnabled`。SSH 转发只保护浏览器到网关的链路，后续 v1 媒体传输仍为明文。有关 HTTPS 反向代理、授权和验收，见 [Web 使用与部署](WEB.md)。

### 2.2 `lrc-host-linux` 是包装脚本

`~/lrc/bin/lrc-host-linux` 只有几百字节，作用是把 host 输出同时写进日志和面板管道
（面板靠 stdout 的 `ready` / `tcp_ready` 事件判断就绪）：

```bash
#!/bin/bash
export RUST_LOG="${RUST_LOG:-lrc_host_linux=debug,lrc_udp=debug}"
exec > >(tee -a /home/yanfa2/lrc/host-debug.log) 2>&1
exec /home/yanfa2/lrc/bin/lrc-host-linux.real "$@"
```

**升级时只替换 `lrc-host-linux.real`**，包装脚本和日志分流不用动。

## 3. 配置文件

### 3.1 面板配置 `~/.config/lrc/config.txt`

改完要**重启面板**才生效（面板退出后由 autostart 单元重新拉起，或重新登录桌面会话）。

| 键 | 当前值 | 说明 |
|---|---|---|
| `password` | （已隐藏） | 仅旧密码模式用；账号模式由目录下发密钥 |
| `listen_port` | `7800` | managed host 的 TCP 兜底端口（只绑 127.0.0.1） |
| `display` | `:1` | 采集的 X11 显示 |
| `monitor` | `DP-1` | 只推一块屏；留空 = 推整张 X root（3840×1080） |
| `region` | 空 | 与 `monitor` 二选一，例如 `1920x1080+1920+0` |
| `video` | `auto` | `off` / `auto` / `h264` |
| `video_bitrate` | `4000000` | bit/s |
| `video_max_fps` | `30` | 视频通道帧率上限 |
| `signal` | `118.24.79.47:7801` | relay 信令 |
| `room` | `1` | 旧密码模式房间；账号模式由目录下发（如 `880956780`） |
| `p2p` | `auto` | **必须 `auto`**：`direct` 打洞失败不会回退 relay |
| `peer_wait` | `10` | host 等客户端配对的窗口（秒），别低于 5 |
| `ssh_host` / `ssh_config` / `remote_port` | `lrc-vps` / `~/.ssh/lrc-ssh-config` / `17800` | 反向隧道（可选） |
| `systemd_unit` | `lrc-host-linux` | 配了就由 systemd 托管 host；本机实际由面板直接拉起，保留无副作用 |

### 3.2 目录缓存

| 文件 | 内容 |
|---|---|
| `~/.config/lrc/personal-device.txt` | 本机 device_id |
| `~/.config/lrc/personal-directory.txt` | 账号快照与设备列表（离线时面板显示的就是它） |

## 4. 端口与链路

| 端口 | 绑定 | 用途 |
|---|---|---|
| `7800/tcp` | 127.0.0.1 | managed host 的 TCP 兜底；外部需 SSH 隧道 |
| `7810/tcp` | 127.0.0.1 | Web 端独立密码模式被控端（`lrc-host-web.service`），仅供 `/ws` 连接 |
| `8088/tcp` | 127.0.0.1 | Web 端远程桌面入口（`lrc-web.service`），浏览器访问 `http://127.0.0.1:8088/` |
| `5900/tcp` | 127.0.0.1 | x11vnc（本地调试） |
| `17800/tcp` | 127.0.0.1 | Windows → yanfa2 旧密码模式的 SSH 反向隧道落点，Web 账号连接不依赖此端口 |
| `udp` 随机 | — | 账号模式由目录下发，走 relay 或打洞 |

**SSH 入口**（Windows 侧）：`~/.ssh/lrc-ssh-config` 里的 `yanfa2` 主机

```
Host yanfa2
  HostName 127.0.0.1
  Port 2222
  User yanfa2
  IdentityFile C:\Users\sss\.ssh\yanfa2_tunnel
  ProxyCommand ssh -F C:\Users\sss\.ssh\lrc-ssh-config -W %h:%p vps-chengdu
```

常用：

```powershell
ssh -F C:\Users\sss\.ssh\lrc-ssh-config yanfa2            # 登录
ssh -F C:\Users\sss\.ssh\lrc-ssh-config -N -L 7800:127.0.0.1:7800 yanfa2   # 本地 7800 转发
```

> 注意：`ssh` 首次连接会提示 `Failed to add the host to the list of known hosts (NUL)`，
> 这是 `UserKnownHostsFile NUL` 的已知噪音，不影响连接。

## 5. 构建环境

这台机器**不直接用 `cargo`**，而是走既有的构建目录 + 包装脚本：

| 项 | 值 |
|---|---|
| 源码目录 | `~/lrc-build`：**git 工作树**（`origin/feat/linux-v2`；`target/` 保留构建缓存） |
| 构建脚本 | `~/build.sh` |
| 部署脚本 | `scripts/deploy-yanfa2.sh`（仓库内；备份→安装→重启→写 deploy.log 一次完成） |
| 工具链 | cargo / rustc 1.99.1，位于 `~/.cargo/bin`（非登录 shell 不在 PATH） |

`~/build.sh` 做了两件必要的事：

```bash
#!/bin/sh
# 这台机器 shell 里配了 http_proxy=127.0.0.1 但本地没有代理，会把 cargo 拉 crates 全拦死
unset http_proxy https_proxy all_proxy no_proxy
unset HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY
export PATH="$HOME/.cargo/bin:$PATH"
cd "$HOME/lrc-build" || { echo "没有 ~/lrc-build"; exit 1; }
exec cargo "$@"
```

**不要在这台机器上直接跑 `cargo`**：会命中代理配置，或者找不到工具链。

### 5.1 同步源码（git 工作树）

`~/lrc-build` 已是 git 工作树（`origin/feat/linux-v2`）。不要再 rsync 覆盖：无法追溯的
tar 快照正是 LRC-011 的根因。升级源码：

```bash
cd ~/lrc-build
git fetch --prune origin
git checkout --force --detach origin/feat/linux-v2   # 或任意 commit/tag
git status --porcelain                              # 必须为空
git rev-parse HEAD                                  # 部署日志会记录
```

从 Windows 开发机（源码必须已 push 到 origin）：

```powershell
ssh -F C:\Users\sss\.ssh\lrc-ssh-config yanfa2 "cd ~/lrc-build && git fetch --prune origin && git checkout --force --detach origin/feat/linux-v2"
```

> 旧 tar 快照与 `~/mxx/lrc` 旁支的处理见 §5.3；`~/lrc/bin` 永远不跟随源码同步。

### 5.2 构建

```bash
~/build.sh build --release -p lrc-linux          # 产出 lrc-host-linux / lrc-client-linux
~/build.sh test -p lrc-linux                      # 可选：单测
```

产物在 `~/lrc-build/target/release/`。

### 5.3 可追溯与可复现构建

- **构建信息注入**：`crates/lrc-host/build.rs` 与 `crates/lrc-linux/build.rs` 在编译期写入
  `LRC_GIT_COMMIT` / `LRC_GIT_DIRTY` / `LRC_BUILD_TIME`（若设置 `SOURCE_DATE_EPOCH` 则优先用它）。
  host 启动日志会打印 `lrc-host-linux <version> commit=<sha> state=clean|dirty built=<UTC>`；
  `strings ~/lrc/bin/lrc-host-linux.real | grep commit=` 也能核对。
- **部署流水**：`scripts/deploy-yanfa2.sh` 会把 `commit / dirty / sha256 / built / ref` 追加到
  `~/lrc/bin/deploy.log`；回滚用同一脚本（`--rollback`），不再手工 `cp`。
- **复现同一 sha256**：同一 commit + 同一工具链 + 同一 `~/lrc-build` 路径下，将
  `SOURCE_DATE_EPOCH` 设为提交时间，构建两次应一致：

  ```bash
  cd ~/lrc-build
  export SOURCE_DATE_EPOCH=$(git show -s --format=%ct HEAD)
  rm -rf /tmp/lrc-repro-a /tmp/lrc-repro-b
  CARGO_TARGET_DIR=/tmp/lrc-repro-a ~/build.sh build --release -p lrc-linux --bin lrc-host-linux
  CARGO_TARGET_DIR=/tmp/lrc-repro-b ~/build.sh build --release -p lrc-linux --bin lrc-host-linux
  sha256sum /tmp/lrc-repro-a/release/lrc-host-linux /tmp/lrc-repro-b/release/lrc-host-linux
  ```

  > release 带 `debug=1`，二进制内嵌源码**路径**；跨路径/跨工具链不保证逐字节相同。
  > 15:04 部署的 v2 二进制早于本机制（无 commit/build 字段），其源码快照已归档在
  > `~/lrc-build-snapshot-20261211.tgz` 与 `~/lrc-build.snapshot-20261211/`（不含 target）。
- **旁支仓库**：`~/mxx/lrc` 是另一份开发 checkout（`master`，比 `origin/feat/linux-v2`
  多 9 个未推送提交，含 Linux 控制端 v2 / 补丁重发 / CC 码率等）。已归档
  `~/yanfa2-master-20261211.bundle`；这些提交**不在** `~/lrc-build` 里，部署前需先 push/merge 到 origin。
- **本次修复提交**：`b2a2055`（ISSUES LRC-001…011）已用 bundle 归档到 `~/lrc-fix-b2a2055.bundle`，
  并在 `~/lrc-build` 建了本地分支 `fix-verify`；工作树默认仍 checkout `origin/feat/linux-v2`。

## 6. 部署与回滚

推荐用仓库内脚本（在 yanfa2 上执行；只替换 `.real`，包装脚本不动）：

```bash
cd ~/lrc-build
bash scripts/deploy-yanfa2.sh --ref origin/feat/linux-v2   # fetch → 构建 → 备份 → 安装 → 重启
bash scripts/deploy-yanfa2.sh --rollback                   # 回到最近一次 .bak-*
bash scripts/deploy-yanfa2.sh --rollback ~/lrc/bin/lrc-host-linux.real.bak-YYYYmmdd-HHMMSS
```

从 Windows 开发机：

```powershell
pwsh -File scripts/remote/deploy-yanfa2.ps1 -Ref origin/feat/linux-v2
pwsh -File scripts/remote/deploy-yanfa2.ps1 -Rollback
```

脚本会打印并记录 commit / 构建时间 / 前后 sha256；`--repro` 用 commit 时间作为
`SOURCE_DATE_EPOCH`，`--no-restart` 只换二进制不重启面板。

手动回退（脚本不可用时）：

```bash
cd ~/lrc/bin
cp -a lrc-host-linux.real.bak-<时间戳> lrc-host-linux.real
systemctl --user restart 'app-lrc\x2dpanel\x2dlinux@autostart.service'
```

> `~/lrc/bin` 里保留着历史备份（`*.bak-YYYYMMDD-HHMM`），确认新版稳定后再清理。

## 7. 验收清单

```bash
# 面板在跑
systemctl --user is-active 'app-lrc\x2dpanel\x2dlinux@autostart.service'   # active

# host 在监听（面板登录并允许被控后）
ss -ltnp | grep 7800                                                      # 127.0.0.1:7800

# managed host 命令行
pgrep -af lrc-host-linux.real | cut -c1-160
# 期望含：--managed --display :1 --monitor DP-1 --signal … --p2p auto

# 日志
tail -n 30 ~/lrc/host-debug.log
```

日志里一次成功会话应有的关键字：

```
lrc-host-linux <版本> commit=<git sha> state=clean|dirty built=<UTC>   # 启动首行（LRC-011）
lrc-host-linux 监听 TCP 127.0.0.1:7800
P2P 打开：信令 118.24.79.47:7801，房间 <room>，模式 auto
--monitor DP-1 → DP-1 1920x1080+0+0 (primary)
第 1 条链路接入：path=relay_udp | direct_udp | tcp
会话建立：path=…
```

Windows 客户端 `--stats` 期望（账号模式，v2 已启用）：`proto=2`、`media_id` 非 0、
`path=relay_udp|direct_udp|tcp`、运动时 `video_fps>0`、静止时 `v2_patch` 增长、`v2_late=0`。

## 8. 协议版本现状

**现状（2026-12-11 起）**：yanfa2 上的 host 已是 **v2 协议**二进制，且同时保留 managed 模式。
Windows 面板连接后窗口标题就是 **`yanfa2`**（不再有「兼容模式」后缀），
`host-debug.log` 里能看到 `proto=2`、`v2 补丁 frame_id=… base=…`、`v2: feedback 应用进度`。

历史：2026-12-06 的二进制是 v1，客户端会先试 v2、被拒后降级并显示「（兼容模式）」。

### 8.1 实现要点（排查时看这里）

- 握手：`negotiate_version(hello.version)` 接受 1/2，`ServerHello.version=min(client,2)`；
  managed 会话（`--managed`）走同一条路径，凭据/nonce 不变。
- v2 分支：`enter_v2` → 发 Host `MediaCaps` → 500ms/300ms 窗口收 ClientCaps（回 `HostCaps`）
  /MediaCaps/ContentHint → 协商 H.264 + 补丁层；窗口内到达的 Input/Ping/剪贴板会排队，不丢。
- 媒体：视频 AU → MediaPacket(0x81)+FEC(0x83)；块模式 → 补丁(0x82)+ANCHOR 基底；
  客户端 feedback(0x84) 驱动锚点确认、CC（仅 UDP 视频态）、FEC 比例；PATCH 态 FEC 单独自适应，
  补丁按 dirty_pending 每 100ms 重发未确认快照，补丁/ANCHOR 大帧按 8Mbps（可配）pacing。
- v1 兼容：`negotiated==1` 时所有 v2 分支不进入，线上字节与旧版一致。

### 8.2 再次升级的步骤（同步源码 → 构建 → 部署）

1. 开发机：`cargo check -p lrc-linux --all-targets`、`cargo test -p lrc-linux`，提交并 push。
2. yanfa2：`cd ~/lrc-build && git fetch --prune origin`（源码走 git，不再 tar/scp 覆盖）。
3. 构建+部署：`bash scripts/deploy-yanfa2.sh --ref origin/feat/linux-v2`
   （fetch、构建、备份、安装、重启面板、写 deploy.log 一次完成；见 §6）。
4. 验收：§7；另确认启动日志首行 `commit=… state=… built=…` 与会话 `proto=2`。

> 回滚随时可用：`~/lrc/bin/lrc-host-linux.real.bak-*` + §6 的回滚命令。
> 已确认可用的回滚点：`lrc-host-linux.real.bak-20261211-1504`（v1 managed）、
> `lrc-host-linux.real.bak-20261211-1305`（v1 managed，同日另一份）。

### 8.3 已知限制与问题台账

> 完整问题清单（含证据/根因/验收标准）见 [`docs/ISSUES.md`](ISSUES.md)。

**已知限制（v2 on yanfa2）**

- 运行中切显示输出 / 采集尺寸变化：host 会重建编码器 + 重置补丁基底并重新发 ANCHOR（会话不断），
  客户端按 `CaptureRect` 更新尺寸；窗口模式 v2 仍未接（v2 不声明 WINDOW_MODE，LRC-008 待定）。
- v2 只用 H.264；`--video off` 时 v2 会话关闭。
- CC 的 target 会落地成编码码率（重启 ffmpeg ~120ms，新首帧为 IDR；<20% 且 <2s 去抖），
  step 暂不调分辨率；PATCH 态 FEC 由 `PatchFecController` 单独控制（进入补丁重置 10%，
  丢包时上调、无丢包约 3s 后回落，下限 5%，上限 `min(fec_max,50)`）。
- 补丁/ANCHOR 发送按 8Mbps 摊开；`LRC_V2_PACE_MBPS=8..20` 可调（默认 8）。普通视频帧不 pacing。
- 补丁模式若遇到大片变化会切视频，来回切换时会重新发 ANCHOR（正常现象，偶有 1-2 帧停顿）。
- PATCH dirty_pending：补丁每 100ms 重发完整未确认快照，feedback 确认后清除；ANCHOR 未确认会重发
  （最多 4 次）后才结束会话，确认前不开补丁。
- Windows 客户端的 v2 降级只针对「对端明确不支持 / 媒体初始化失败」，瞬时超时继续 v2；Linux 控制端已接 v2（05b1303，LRC-006 已修复）。

## 9. 排障

| 现象 | 可能原因 | 处理 |
|---|---|---|
| 客户端标题「（兼容模式）」 | host 仍是 v1（见 §8），或 v2 协商失败后降级 | 看 `host-debug.log` 里的 `v2 媒体协商` / `拒绝` 行 |
| 客户端报「对端 6.0 秒无响应（NAT 映射可能已过期）」 | relay 配对窗口错过 / `p2p=direct` 不回退 relay / 网络抖动 | 确认 `p2p=auto`、`peer_wait≥10`；重连一次 |
| 面板设备列表显示「离线 · 最后在线 …」 | 目录心跳失败或账号未登录 | 面板重新登录；检查 `personal-directory.txt` |
| 面板提示「旧密码服务 … 仍在运行」 | `lrc-host-linux.service` 被启用 | `systemctl --user disable --now lrc-host-linux` |
| `7800` 不监听 | 面板未登录 / 未允许被控 / host 刚崩溃 | 看 `host-debug.log` 尾部；重启面板 |
| 日志 `还原输入法 libpinyin 失败` | ibus 会话里没有该引擎 | 无害，忽略 |
| 同机测试画面递归镜像 | 控制端窗口被自己采集 | 用 `--display`/`--monitor` 避开，或异机测试 |
| x11vnc 黑屏 | `XAUTHORITY` 路径变了 | 按 `lrc-x11vnc.service` 里的 `/run/user/1000/gdm/Xauthority` 核对 |

### 9.1 常用诊断命令

```bash
# 谁在跑
pgrep -af 'lrc-(host|panel)'

# 端口
ss -ltnp | grep -E '7800|5900|17800'

# 面板状态
systemctl --user status 'app-lrc\x2dpanel\x2dlinux@autostart.service' --no-pager

# host 日志（实时）
tail -f ~/lrc/host-debug.log

# 显示器名字与布局
DISPLAY=:1 xrandr --query
```

## 10. 相关文档

- [LINUX.md](LINUX.md)：Linux 平台实现（采集/输入/光标）与通用部署
- [../spec/PROTOCOL.md](../spec/PROTOCOL.md)：线格式与握手
- [../spec/REALTIME-MEDIA.md](../spec/REALTIME-MEDIA.md)：v2 媒体管线与实现状态（yanfa2 已启用）
- [VPS-DEPLOY.md](VPS-DEPLOY.md)：relay 所在 VPS 的部署与路由规则
- [PERSONAL-DIRECTORY-DEPLOY.md](PERSONAL-DIRECTORY-DEPLOY.md)：账号/个人目录模式
