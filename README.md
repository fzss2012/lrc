# lrc — 轻量自研远控（B 路线）

按 `ToDesk-逆向调研与自建远控方案.md` §6 的 B 路线实现：**只做单流点对点**，
核心三件事优先于编码器选型。

1. **零变化零发送**：DXGI dirty rect + 块哈希，静止时线上 0 字节
2. **块级脏区**：64×64 块，未变块不发
3. **文字无损 / 图像有损逐块分流**：zstd(左预测) ⇄ JPEG，按块自动选小者

[ToDesk 安装包静态调研与 LRC 实测](docs/TODESK-REA.md) 记录了 Linux 静止采集、桌面端补丁重发和 Web 增量绘制的改动与复测方法。

## 仓库结构（2026-12-05 起单仓）

| 路径 | 内容 |
|---|---|
| `crates/` | Rust 协议/传输/采集/编码/被控/主控/relay/目录，Windows + Linux |
| `apps/pico/` | PICO Spatial 主控端（Kotlin/Android），原 `pico-desktop` 仓库 |
| `apps/harmony/` | HarmonyOS 主控 + 投屏/协助（ArkTS + NAPI），原 `lrc-harmony` 仓库 |
| `spec/` | 协议规范、能力协商、测试向量（[PROTOCOL.md](spec/PROTOCOL.md) · [CAPABILITIES.md](spec/CAPABILITIES.md)） |
| `docs/` | 长期路线（[PLATFORM-ROADMAP.md](docs/PLATFORM-ROADMAP.md)）、协同分析、单仓迁移、部署与使用文档 |

三端都改协议时，先在 `crates/lrc-proto` 和 `spec/` 收口，再同步 Kotlin/ArkTS。

## 实测（本机 1080p 双屏，详见 docs/MEASUREMENTS.md）

| 场景 | 实测带宽 |
|---|---|
| 完全静止 | **0 B/s** |
| 连续打字 | **16.8 kbps** |
| 高速滚动 | 2.4 Mbps |
| 网页视频流 | 6–50 Mbps（M2 换 H.264 硬编） |

## 布局

| crate | 职责 |
|---|---|
| `lrc-proto` | 线格式（帧/消息/握手/输入事件），无第三方依赖 |
| `lrc-codec` | 块编码：无损(zstd+左预测) / 有损(JPEG) / raw |
| `lrc-capture` | Windows DXGI Desktop Duplication 采集 + dirty/move rect + 块哈希 + 光标 |
| `lrc-render` | D3D11 呈现 |
| `lrc-transport` | 长度前缀帧收发（TCP 起步，后续 QUIC） |
| `lrc-host` | 被控端：采集→差分流→编码→发送；回放输入（SendInput） |
| `lrc-client` | 主控端：窗口 + 收流→解码→呈现；采集本地输入回传 |
| `lrc-bench` | 离线带宽基准（真实桌面帧 + 五种场景） |
| `lrc-video` | （M2）NVENC 视频通道 |
| `lrc-panel-linux` | Linux（X11）图形控制面板（对应 Windows `lrc-panel`）：进程内跑监督器，管理被控端/远程视口 |
| `lrc-web` | [浏览器远程桌面](docs/WEB.md)，支持 LRC 账号选设备与本机共享密码两种入口 |

线格式与行为契约见 [spec/PROTOCOL.md](spec/PROTOCOL.md)，能力协商见 [spec/CAPABILITIES.md](spec/CAPABILITIES.md)，
工程规范见 [spec/DEVELOPMENT-GUIDE.md](spec/DEVELOPMENT-GUIDE.md)，长期路线见 [docs/PLATFORM-ROADMAP.md](docs/PLATFORM-ROADMAP.md)，
使用手册见 `docs/USAGE.md`，实测数据见 `docs/MEASUREMENTS.md`，
**Linux（X11）被控端/控制端/图形控制面板见 `docs/LINUX.md`**（面板见其中「控制面板（lrc-panel-linux）」一节），
**yanfa2 运维见 `docs/YANFA2.md`**，
**VPS 部署（lrc-relay）见 `docs/VPS-DEPLOY.md`**（含本次腾讯云部署的真实记录与排障清单），
[Web 使用与部署](docs/WEB.md) 包含两种登录方式、yanfa2 部署与信任边界。另见 [Web 技术调研](docs/WEB-REMOTE-SURVEY.md)。

## 快速开始

Windows 和 Linux（X11）面板支持用同一个账号连接自己的多台电脑。先部署账号与设备目录，每台电脑将本平台同一次构建生成的面板、被控端和控制端放在同一目录。在两端打开面板并登录，从「我的其他电脑」选中对方，点击「连接」。[账号与目录部署](docs/PERSONAL-DIRECTORY-DEPLOY.md) · [面板使用说明](docs/USAGE.md#个人账号面板)

```powershell
cargo build --release --locked -p lrc-panel -p lrc-host -p lrc-client
target\release\lrc-panel.exe
```

独立运行主控端和被控端时，也可以按地址连接。

```powershell
cargo build --release
# 被控端（需要能看到桌面/被采集的屏）
target\release\lrc-host.exe --listen 0.0.0.0:7800 --password 1234 --display 0 --stats
# 主控端
target\release\lrc-client.exe --connect 127.0.0.1:7800 --password 1234 --stats
```

Linux（X11）在桌面终端构建三个程序并打开面板。使用与 Windows 相同的账号和密码登录，从「我的其他电脑」选择目标。Linux 使用系统钥匙环保存设备凭据。[Linux 依赖与旧版迁移](docs/LINUX.md#个人账号登录)

```bash
cargo build --release -p lrc-linux --bin lrc-host-linux --bin lrc-client-linux \
                      -p lrc-panel-linux --bin lrc-panel-linux
target/release/lrc-panel-linux
```

也可以从 Windows 一键构建+安装（含桌面菜单入口）：
`powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Monitor DP-1`。

### Web 端（浏览器远程桌面）

目标电脑先在 LRC 面板登录并开启「允许本机被控」。在运行网关的机器上执行

```bash
cargo build --release --locked -p lrc-web
./target/release/lrc-web --listen 127.0.0.1:8088 --host 127.0.0.1:7810
```

打开 <http://127.0.0.1:8088/>，默认选「LRC 账号」。登录同一账号，在「我的电脑」中选择可用设备。仅在可信网关登录，网关会接收登录密码并经 HTTPS 访问账号目录。

目标面板旁安装 [WebRTC 助手](apps/lrc-webrtc/README.md) 并启用自动 P2P 后，浏览器优先直连目标。首轮收到应答但 ICE 探测超时时，浏览器再试一次，优先由浏览器发起探测。**WebRTC 直连也使用 UDP**，点击状态栏的链路名称可查看画面实际经过的节点和回退原因。

若网关与受管被控端在同一台电脑，可在上述网关启动命令前加 `LRC_WEB_LOCAL_PORT=7800`。浏览器无法直连时，网关核对本机身份和授权，优先通过回环 TCP 接入。其他电脑或本机端口不可达时，网关尝试 UDP 直连，最后才使用 UDP 中继。详见 [Web 部署、VPN 分流与排障](docs/WEB.md)。

「本机密码」连接 `--host` 指定的独立密码模式被控端，示例用 `7810`。使用账号时无需启动此被控端。两种方式都使用 v1 块画面，支持键鼠、中文输入、文本剪贴板和多屏切换，暂不支持视频编码、音频或文件传输。远程访问网关请用 SSH 转发或明确配置的同源 HTTPS。WebRTC 直连使用 DTLS 加密，网关到被控端的媒体仍为明文。

## 验收脚本

```powershell
scripts\verify-e2e-v2.ps1 -HostDisplay 1 -ObserveSeconds 8     # 像素 + 静止码率
scripts\measure-phase.ps1 -Mode typing -HostDisplay 1           # 办公场景带宽
target\release\capture-probe.exe --display 1 --seconds 3 --timeout 0
cargo run --release -p lrc-bench -- --frames 120
```
## Phase 0（地基收口）状态

> 完整交付/验收/未完成项见 [RELEASES.md](RELEASES.md)（0.2.0-rc.1）与 [docs/PLATFORM-ROADMAP.md](docs/PLATFORM-ROADMAP.md) §4。

已完成（2026-12-05）：

- **能力协商**：Rust host/client、PICO、Harmony 全部接入 ClientCaps/HostCaps；老客户端按 legacy 走块模式，移动端不再需要被控端加 `--video off`。
- **窗口模式被控端 C1–C7（W-A 裁剪式）**：Windows lrc-host 支持 WindowList/SelectWindow/CaptureRect/FrameRate + 输入 origin；PICO/Harmony 客户端侧已有窗口 UI（真机联调待做）。
- **conformance**：spec/vectors/ 是唯一事实来源，三端读取同一组向量（Rust 校验器 + PICO JVM 测试 + Harmony 生成常量）。
- **CI**：.github/workflows/ci.yml（Rust Windows 全量 / Ubuntu 共享核心、PICO JDK17、向量同步、self-hosted 窗口实机）。
- **发布**：scripts/release.ps1 生成 desktop/pico/harmony 三个 0.2.0-rc 产物 + SHA256SUMS + 发布说明。

验证命令：

```powershell
cargo test --workspace
cargo run -p lrc-conformance -- verify --dir spec/vectors
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-window-host.ps1      # 真实桌面：C1–C7 + 老客户端兼容
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-pico-device.ps1      # PICO 真机：装 APK→连接→窗口列表（需 adb 设备）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/release.ps1 -Version 0.2.0-rc.1
```
