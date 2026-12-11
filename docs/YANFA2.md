# yanfa2（Linux 被控端）运维手册

> 状态：2026-12-11。本文只描述 **yanfa2 这台机器**的实际部署与运维；平台实现（X11 采集、
> XTEST 输入、XFixes 光标）见 [LINUX.md](LINUX.md)，协议见 [../spec/PROTOCOL.md](../spec/PROTOCOL.md)。

## 1. 这台机器是什么

| 项 | 值 |
|---|---|
| 角色 | 长期在线的 Linux 被控端（同时也能作为控制端） |
| 系统 | Ubuntu 24.04.4 LTS，内核 6.17，**X11**（Xorg 在 `:1`） |
| 硬件 | 32 核 / 64 GB / RTX 5090 |
| 显示 | 双屏：`DP-1` 1920×1080+0+0（primary）、`HDMI-0` 1920×1080+1920+0；X root = **3840×1080** |
| 对外方式 | **账号模式**（个人目录 + managed host），不是密码模式 |
| 入口 | 只绑 127.0.0.1，外部一律 SSH 隧道或 relay |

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

### 2.1 `lrc-host-linux` 是包装脚本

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
| `password` | `1234` | 仅旧密码模式用；账号模式由目录下发密钥 |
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
| `5900/tcp` | 127.0.0.1 | x11vnc（本地调试） |
| `17800/tcp` | 127.0.0.1 | 反向隧道落点（Windows → yanfa2 的旧直连路径） |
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
| 源码目录 | `~/lrc-build`（**不是 git 仓库**，是同步过去的源码快照） |
| 构建脚本 | `~/build.sh` |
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

### 5.1 同步源码

从 Windows 开发机同步（排除构建产物）：

```powershell
# 在 D:\lrc 下执行
rsync -az --delete \
  --exclude target --exclude .git --exclude dist --exclude captures \
  --exclude .dsh-tmp \
  -e "ssh -F C:\Users\sss\.ssh\lrc-ssh-config" \
  ./ yanfa2:~/lrc-build/
```

> 没有 rsync 时用 `scp -r` 或 `git bundle`；关键是**不要覆盖 `~/lrc/bin`**。

### 5.2 构建

```bash
~/build.sh build --release -p lrc-linux          # 产出 lrc-host-linux / lrc-client-linux
~/build.sh test -p lrc-linux                      # 可选：单测
```

产物在 `~/lrc-build/target/release/`。

## 6. 部署与回滚

```bash
cd ~/lrc/bin

# 1) 备份当前二进制
cp -a lrc-host-linux.real lrc-host-linux.real.bak-$(date +%Y%m%d-%H%M)

# 2) 替换（只换 .real，包装脚本不动）
install -m 755 ~/lrc-build/target/release/lrc-host-linux lrc-host-linux.real

# 3) 重启面板（会连带重启 managed host）
systemctl --user restart 'app-lrc\x2dpanel\x2dlinux@autostart.service'
# 或者在面板里「退出程序」再从应用菜单打开
```

回滚：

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
  客户端 feedback(0x84) 驱动锚点确认、CC（仅 UDP 视频态）、FEC 比例。
- v1 兼容：`negotiated==1` 时所有 v2 分支不进入，线上字节与旧版一致。

### 8.2 再次升级的步骤（同步源码 → 构建 → 部署）

1. 开发机：`cargo check -p lrc-linux --all-targets`、`cargo test -p lrc-linux`。
2. 打包同步：`tar -cf /tmp/src.tar Cargo.toml Cargo.lock crates spec docs scripts`
   → `scp` 到 yanfa2 → 在 `~/lrc-build` 里 `tar -xf`（**不要覆盖 `~/lrc/bin`**）。
3. 构建：`~/build.sh build --release -p lrc-linux`。
4. 部署：备份 `lrc-host-linux.real` → `install -m 755` 新二进制 → 重启面板（§6）。
5. 验收：§7；另确认 `--managed` 可用（新二进制必须支持，否则面板拉不起来）。

> 回滚随时可用：`~/lrc/bin/lrc-host-linux.real.bak-*` + §6 的回滚命令。
> 已确认可用的回滚点：`lrc-host-linux.real.bak-20261211-1504`（v1 managed）、
> `lrc-host-linux.real.bak-20261211-1305`（v1 managed，同日另一份）。

### 8.3 已知限制与问题台账

> 完整问题清单（含证据/根因/验收标准）见 [`docs/ISSUES.md`](ISSUES.md)。

**已知限制（v2 on yanfa2）**

- 运行中切显示/窗口模式、采集尺寸变化会结束 v2 会话（客户端回退 v1）；窗口模式 v2 暂未接。
- v2 只用 H.264；`--video off` 时 v2 会话关闭。
- CC 的 target/step 只记日志（不重启编码器、不调分辨率）；FEC 比例会跟随反馈。
- 补丁模式若遇到大片变化会切视频，来回切换时会重新发 ANCHOR（正常现象，偶有 1-2 帧停顿）。
- 补丁丢包没有 dirty_pending 重发，靠下一次像素变化或客户端 `KeyframeRequest` 恢复。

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
- [../spec/REALTIME-MEDIA.md](../spec/REALTIME-MEDIA.md)：v2 媒体管线（yanfa2 尚未启用）
- [VPS-DEPLOY.md](VPS-DEPLOY.md)：relay 所在 VPS 的部署与路由规则
- [PERSONAL-DIRECTORY-DEPLOY.md](PERSONAL-DIRECTORY-DEPLOY.md)：账号/个人目录模式
