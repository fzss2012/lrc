# lrc Web 端远程桌面技术调研（浏览器接入）

> **目标**：为 lrc 评估“打开浏览器即可远控”的 Web 入口，覆盖架构、延迟/清晰度、浏览器兼容性、输入/剪贴板/音频/文件、认证/TLS、部署复杂度，以及和现有 lrc-host 协议的集成方式。
>
> **范围**：只聚焦“浏览器如何接入远程桌面”。通用远控的编码器、采集 API、FEC/CC、VDI 对比不重复，见 [REMOTE-DESKTOP-TECH-SURVEY.md](REMOTE-DESKTOP-TECH-SURVEY.md)（2026-12-10）。
>
> **方法**：优先官方文档、标准和源码；第三方实测仅作体验参考，厂商宣传单独标注。检索/访问日期：**2026-12-17**。lrc 现状以本仓库文档与代码为准，标为 `lrc 仓库`。
>
> **证据分级**：`官方` = 厂商/标准组织/开源项目官方文档或源码；`第三方` = 独立实测、竞品自测或第三方文章；`厂商口径` = 官方宣传、未经独立验证；`未找到` = 本次检索无可靠公开数据。

---

## 0. 一页结论

1. **浏览器远控有两条工程路线。** ① **协议转换 + 画布指令**：noVNC/KasmVNC（RFB 系）、Apache Guacamole（RDP/VNC/SSH 网关），把桌面编码成图像/绘制指令经 WebSocket 发给浏览器；② **实时媒体网关**：Selkies、RustDesk Web、Chrome Remote Desktop、Moonlight/Sunshine 社区 Web 方案，用 WebSocket/WebRTC 传视频或块，浏览器用 Canvas、WebCodecs 或 WASM 解码。路线①成熟、协议语义简单，但体验上限受指令/图像管线约束；路线②体验上限高，但需要媒体栈和更强的浏览器能力。
2. **没有现成方案能“包一层”复用 lrc-host。** noVNC 需要另装 VNC 服务端，KasmVNC 与 Selkies 是 Linux 专用（Windows 主机没有对应服务端），Guacamole 需要目标机已有 RDP/VNC/SSH 且自带 Java+guacd 栈，RustDesk Web 是另一套协议/账号且自托管有 Server Pro 门槛，Chrome Remote Desktop 是 Google 托管的闭源服务（不可自托管）。包装它们等于二次抓屏、二次编码、另起认证体系，并丢掉 lrc 的零变化零发送和账号目录。
3. **可横向对比的实测很有限，且只能降级参考。** 本次找到的唯一跨方案对比来自 voxl 项目自测（`第三方`：竞品自测、无 GPU 的 Linux VM、原生解码客户端，不是浏览器解码）：LAN 滚动场景 selkies 56.8fps/85ms、KasmVNC 51.7fps/99ms、noVNC 6.7fps/198ms（中位延迟）；10Mbps/40ms RTT 下 KasmVNC 降至 8.3fps、noVNC 2.6fps，selkies 55.6fps；全屏动画 LAN 下 selkies 54.8fps、KasmVNC 34.2fps、noVNC 5.9fps（以上为 [voxl 第三方自测](https://github.com/shuv1337/voxl)）。Guacamole、Chrome Remote Desktop、RustDesk Web 的公开可复现实测：**未找到**。
4. **浏览器能力是边界条件（2026-12-17 快照）。** WebRTC 已 Widely Available（自 2022-07）[官方](https://web-platform-dx.github.io/web-features-explorer/features/webrtc/)；WebCodecs 支持 Chrome/Edge 94、Firefox 130、Safari 26，但 Firefox Android 不支持且仍属 Limited availability [官方](https://web-platform-dx.github.io/web-features-explorer/features/webcodecs/)；WebTransport 支持 Chrome 97、Firefox 114、Safari 26.4，自 2026-03 起属 Baseline 2026 newly available，且强制 HTTPS [官方](https://web-platform-dx.github.io/web-features-explorer/features/webtransport/) [MDN](https://developer.mozilla.org/en-US/docs/Web/API/WebTransport_API)；`DecompressionStream("zstd")` 在 Chrome/Safari 尚不支持、Firefox 138 仅在 pref 后 [MDN BCD](https://github.com/mdn/browser-compat-data/blob/main/api/DecompressionStream.json)，所以块模式的 zstd 解码在 MVP 必须自带 WASM zstd（第三方实测 zstd-wasm 解码 522.6 MiB/s [第三方](https://github.com/shiguredo/zstd-rs)）。
5. **WASM 解码适合 zstd 小块，不适合实时视频。** ffmpeg.wasm 官方 benchmark 中，webm→mp4 转码耗时 128.8s（单线程，原生 FFmpeg 为 5.2s，约 0.04x）/60.4s（多线程，约 0.08x）；官方 FAQ 也承认 WASM 明显慢于原生 [官方](https://ffmpegwasm.netlify.app/docs/performance/)。实时视频应走 WebCodecs，ffmpeg.wasm 只做非实时兜底。
6. **lrc 的现有资产与浏览器天然契合。** lrc 已有零变化零发送（静止 0 B/s、连续打字 16.8 kbps、高速滚动 2.4 Mbps）、64×64 块级无损（zstd+左预测/调色板）/JPEG/RAW、输入回放、窗口模式、账号目录与短期 HMAC 授权；浏览器 Canvas 适合逐块绘制，zstd 解压成本可控。浏览器也能直接使用 lrc 的块模式，不需要先做视频编码 [lrc 仓库](../README.md)。
7. **选型建议：采用“lrc 原生 Web 入口”（Rust 网关 + 浏览器前端，复用 lrc-host 协议）作为产品方案，不采用包装 noVNC/KasmVNC/Guacamole/Selkies 的方案。** 现成方案最多用于 Linux 测试机上的短期对照原型；Windows 主机和 lrc 账号体系必须以 lrc 原生入口为主线。
8. **最小可用路径**：新增 Rust 网关（暂名 `lrc-web`），作为 lrc 控制端复用 `lrc-proto`/`lrc-transport` 连接现有 `lrc-host`；浏览器经 HTTPS/WSS 连网关。MVP 只做块模式（LOSSLESS/JPEG/RAW）+ 鼠标键盘 + 文本剪贴板 + 显示器/窗口切换 + 账号登录，不启用音频/视频；先做到“能看能控、静止低流量、断线可恢复”，再演进到 WebCodecs H.264 与 WebTransport/WebRTC（60fps 目标见 [账号规格](../docs/SPEC-PERSONAL-REMOTE.md)，弱网）。前提：浏览器↔网关必须 TLS，网关↔主机之间的明文媒体只能走回环/受信网络或 SSH 隧道。

---

## 1. 方案对比

### 1.1 架构、能力与浏览器兼容

| 方案 | 服务端抓屏/编码与传输 | 浏览器解码 | 输入/剪贴板/音频/文件 | 浏览器兼容 | 许可/定位 |
|---|---|---|---|---|---|
| **noVNC** | 依赖 VNC 服务端（x11vnc、TigerVNC 等）抓屏并按 RFB 编码；websockify 做 WebSocket↔TCP 代理 [官方](https://github.com/novnc/noVNC/blob/master/README.md) | 浏览器 JS/Canvas 解 RFB 编码（raw/copyrect/rre/hextile/tight/tightPNG/ZRLE/JPEG/Zlib/H.264）；v1.6.0 新增 H.264/Zlib 编码，v1.7.0 改进 H.264 探测 [官方](https://github.com/novnc/noVNC/releases) | 键鼠、触摸手势；剪贴板 Unicode 文本；**无音频**（README 功能表未列，issue #302 仍 open，PR #2107 未合并）；**无文件传输**（issue #169 open）[官方 issue](https://github.com/novnc/noVNC/issues/302) | 最低 Chrome 89/Firefox 89/Safari 15/Opera 75/Edge 89；支持 iOS/Android [官方](https://github.com/novnc/noVNC/blob/master/README.md) | MPL-2.0；纯浏览器端，需另配 VNC 服务端+websockify |
| **KasmVNC** | Linux X11 的 web-native VNC 服务端，内建 Web 服务；默认 WebSocket；JPEG/WebP 动态混合、QOI 无损（LAN）、视频模式 H.264/H.265/AV1（1.5.0 起，VAAPI/NVENC）[官方](https://docs.kasmvnc.com/docs/release_notes/1.5.0) | WebSocket 收图/视频；WebCodecs 视频；WebRTC UDP（1.5.2 服务端文档仍标 Experimental 且称不支持 TURN；master README 则列出 TURN 与 WebCodecs H.264/H.265/AV1，见 §1.3 版本差异）[官方](https://docs.kasmvnc.com/docs/1.5.2/serverside) | 键鼠/触摸、相对鼠标（1.5.0）、多显示器、共享会话读写；Chromium 无缝/二进制剪贴板（文本/图片）；核心文档未提音频（issue #130 仍 open），LinuxServer Kclient 包装层提供音频与文件访问 [官方](https://docs.linuxserver.io/images/docker-baseimage-kasmvnc/) [官方 issue](https://github.com/kasmtech/KasmVNC/issues/130) | Chromium 系最佳；Firefox 部分功能不可用；Safari 直连不支持（WebSocket 上 Basic Auth 限制）[官方](https://docs.kasmvnc.com/) | GPL-2.0；Linux-only |
| **Selkies** | Linux X11/Wayland 原生；Rust pixelflux 采集+编码（NVENC/VA-API/Jetson/V4L2 或软件）、pcmflux 音频；H.264/H.265/VP8/VP9/AV1+MJPEG，两端支持时 4:4:4 [官方](https://docs.selkies.io/latest/) | 默认纯 WebSocket（单端口即可，如 8080）；WebRTC 为 opt-in（需 TURN/coTURN 端口）[官方](https://docs.selkies.io/latest/) | 双向剪贴板（文本+图片）、文件、打印、麦克风/摄像头、手柄、键鼠/触摸 [官方](https://docs.selkies.io/latest/) | Chromium、Firefox、Safari [官方](https://docs.selkies.io/latest/) | MPL-2.0；Linux-only |
| **Apache Guacamole** | 浏览器↔Java Web 应用（认证/隧道）↔C 守护进程 guacd（RDP/VNC/SSH/Telnet/K8s 插件）↔目标机；Guacamole 文本协议经 HTTP 或 WebSocket [官方](https://guacamole.apache.org/doc/gug/guacamole-architecture.html) | 浏览器 `guacamole-common-js`；WebSocket 不可用时退 HTTP 隧道（经 AJP 会强制 HTTP 且性能下降）[官方](https://guacamole.apache.org/doc/gug/introduction.html) | 剪贴板、上传/下载、多连接与共享、触屏/屏幕键盘；common-js 自动处理 audio/video 指令，VNC 音频经 PulseAudio 旁路；文件经 SFTP/RDP 重定向等 [官方](https://guacamole.apache.org/doc/gug/using-guacamole.html) | 任何现代标准浏览器，支持手机/平板 [官方](https://guacamole.apache.org/doc/gug/introduction.html) | Apache-2.0；协议无关网关，目标机需已有 RDP/VNC/SSH |
| **RustDesk Web** | 浏览器仅作控制端；Web 客户端 V2 预览于 2024-10 发布；自托管 Web 端需 WSS 反向代理 `/ws/id`、`/ws/relay` 到 21118/21119 [官方](https://rustdesk.com/blog/rustdesk-web-client-v2-preview/) | WSS 经 ID/relay；1.5.0 起支持 WebRTC DataChannel 直连（自托管默认关闭，需 `enable-webrtc=Y`；Server Pro 文档自 1.8.7 支持），直连可避开中继延迟/带宽限制，编解码仍由 RustDesk 负责 [官方](https://rustdesk.com/blog/rustdesk-1-5-0-webrtc-qos/) | V2 增强解码、国际键盘、剪贴板（文本+图片）、文件传输；官方提醒剪贴板权限与键盘处理因浏览器而异 [官方](https://rustdesk.com/blog/rustdesk-web-client-v2-preview/) | 官方未给完整兼容矩阵（未找到）；第三方 wiki 称 HTTPS 下用 WebCodecs、HTTP 下回退 MSE H.264 [第三方](https://github.com/marcpope/cortendesk/wiki/Web-Client) | Web 端为 Server Pro/公共 Web 服务功能；自托管需满足许可门槛（用户数×10+设备数≥400）；不能作无人值守被控端 [官方](https://rustdesk.com/blog/rustdesk-web-client-v2-preview/) |
| **Chrome Remote Desktop** | 被控机安装主机组件；Chromoting 协议使用 WebRTC（Chromium 源码中为“用于 CRD 数据传输的 WebRTC TCP socket”）[官方源码](https://chromium.googlesource.com/chromium/src/+/2bc771681e3200fa3b5a30aa0c844d735a51fef2/remoting/protocol/stream_packet_socket.cc)；服务端/信令由 Google 托管 [官方](https://support.google.com/chrome/a/answer/16364503?hl=en) | 浏览器访问 remotedesktop.google.com；P2P 协商与 TURN/STUN 信令，需放行 443 与 3478（TCP+UDP）以及动态 UDP 端口范围 [官方](https://support.google.com/chrome/a/answer/16364503?hl=en) | 官方帮助未给完整能力矩阵；第三方教程称无内建直接文件传输、以剪贴板/云盘代替（第三方，官方说明未找到）[第三方](https://tsplus.net/zh_tw/how-to-transfer-files-using-chrome-remote-desktop/) | 官方步骤要求在电脑上打开 Chrome；被控主机支持 Windows/Mac/Linux；移动端需 App [官方](https://support.google.com/chrome/answer/1649523?hl=en) | 闭源 SaaS，不可自托管/嵌入 lrc |
| **Moonlight/Sunshine Web** | 官方：Sunshine 是向 Moonlight 客户端串流的自托管主机；Moonlight 官方提供各平台客户端（含 ChromeOS），**未提供浏览器 Web 客户端**；Sunshine Web UI 仅用于配置/配对 [官方](https://github.com/LizardByte/Sunshine) [官方](https://moonlight-stream.org/) | 社区项目：moonlight-web-stream 用 Sunshine + WebRTC 转发、可回退 WebSocket、WebCodecs 依赖安全上下文、STUN/TURN 可配 [第三方社区](https://github.com/MrCreativ3001/moonlight-web-stream)；MoonlightWeb 自带采集/编码，WebRTC DataChannels+RTP、WebCodecs，支持 H.264/HEVC/AV1 与 Opus [第三方社区](https://github.com/linckosz/moonlight-web) | 社区项目覆盖键鼠、手柄、剪贴板、音频；MoonlightWeb 另含麦克风、触摸 [第三方社区](https://github.com/linckosz/moonlight-web) | 社区项目要求现代浏览器+HTTPS（WebCodecs/Keyboard Lock/Gamepad）；无官方兼容矩阵 [第三方社区](https://github.com/MrCreativ3001/moonlight-web-stream) | moonlight-web-stream GPL-3.0、MoonlightWeb GPL-3.0；游戏串流导向，配对/协议与 lrc 不同 |

### 1.2 延迟、清晰度、认证、部署对比

| 方案 | 延迟/清晰度证据 | 认证与 TLS | 部署复杂度 | 对 lrc 的可复用性 |
|---|---|---|---|---|
| **noVNC** | 官方无统一延迟数据（未找到）；voxl 第三方（x11vnc+noVNC Tight，2560×1600 无 GPU VM）LAN 滚动 6.7fps、p50/p99 198/301ms；10Mbps/40ms 2.6fps [第三方自测](https://github.com/shuv1337/voxl)；清晰度由 VNC 服务端编码决定 | VNC 认证（none/classical/RealVNC RSA-AES/Tight/VeNCrypt Plain/XVP 等）[官方](https://github.com/novnc/noVNC/blob/master/README.md)；TLS 由 websockify 证书或反向代理提供 [官方](https://github.com/novnc/noVNC/blob/master/README.md) | 低：VNC 服务端+websockify+静态页；Windows 还需额外 VNC 服务端 | 只能借鉴前端思路；无法复用 lrc-host、lrc 账号和协议 |
| **KasmVNC** | 官方无端到端 ms；厂商口径称 1.4.0 多线程使低端客户端帧率提升“超过 100%”、双高端约 12%（LAN High quality 自测）[官方](https://docs.kasmvnc.com/docs/release_notes/1.4.0)；WebP 比 JPEG 约省 30% 带宽（厂商口径）[官方](https://docs.kasmvnc.com/)；voxl 第三方：LAN 滚动 51.7fps/99/135ms，10Mbps/40ms 8.3fps，全屏动画 34.2fps [第三方自测](https://github.com/shuv1337/voxl) | HTTPS Basic Auth；内置 TLS（`require_ssl` 默认 true）；用户权限 read/write/owner [官方](https://docs.kasmvnc.com/docs/1.5.2/serverside) | 中：Linux 安装包/容器；X11 会话；WebRTC/TURN 视版本配置 | 浏览器端 UX（视频模式、剪贴板、多屏、相对鼠标）可借鉴；Linux-only 且自有认证/协议 |
| **Selkies** | 厂商口径“Full HD 至少 60fps” [官方](https://docs.selkies.io/latest/)；voxl 第三方：LAN 滚动 56.8fps/85/106ms，10Mbps/40ms 55.6fps/152/261ms，5Mbps/60ms 27.9fps 且延迟 2.7/3.7s；全屏动画 LAN 54.8fps [第三方自测](https://github.com/shuv1337/voxl)；支持 4:4:4 与 MJPEG 兜底 [官方](https://docs.selkies.io/latest/) | 默认 Basic Auth；支持 secure mode token；TLS 默认开启（自签证书，可换正式证书）[官方](https://docs.selkies.io/latest/) | 高：Linux 桌面/容器镜像、服务栈多（PipeWire/GPU/TURN）；WebRTC 需放行 TURN 端口 | 与“lrc 网关”架构最接近的参考；Linux-only，不复用 lrc-host |
| **Apache Guacamole** | 官方无统一延迟数据（未找到）；RDP 性能选项默认关闭以节省带宽 [官方](https://guacamole.apache.org/doc/gug/configuring-guacamole.html)；第三方分析指出画面须在网关侧重表达与再编码 [第三方](https://www.idc10000.net/news/content/9545.html) | 用户认证扩展：JDBC/LDAP/TOTP/Duo/OIDC/SAML/RADIUS 等 [官方](https://guacamole.apache.org/doc/gug/guacamole-architecture.html)；TLS 推荐反向代理终止，官方称生产部署“强烈建议” [官方](https://github.com/apache/guacamole-manual/blob/main/src/reverse-proxy.md) | 高：Java Servlet 容器（如 Tomcat）+guacd+可选 DB+反向代理；目标机需 RDP/VNC/SSH [官方](https://guacamole.apache.org/doc/gug/installing-guacamole.html) | 企业认证/网关经验可参考；协议与 lrc 完全不同，Windows 需另开 RDP/VNC |
| **RustDesk Web** | 官方未给 Web 端量化延迟/帧率（未找到）；官方称 1.5.0 WebRTC 直连可避开中继延迟与带宽限制 [官方](https://rustdesk.com/blog/rustdesk-1-5-0-webrtc-qos/) | 自托管 WSS+CORS；Server Pro 集成与许可门槛；WebRTC 需显式开启 [官方](https://rustdesk.com/blog/rustdesk-web-client-v2-preview/) | 中高：需 RustDesk Server Pro（或公共 Web 端连自建服务器）；浏览器端未作为独立组件提供 | 架构参考（WSS 中继 + WebRTC 直连）；不能复用 lrc-host，另一套协议/账号 |
| **Chrome Remote Desktop** | 官方未公开帧率/延迟/清晰度数据（未找到）；体验依赖 Google 基础设施和网络自适应 | Google 账号 + Google 服务；TURN/STUN；不可自托管 | 对用户低（安装主机组件即可）；对 lrc 集成不可行 | 不可复用；仅作“WebRTC+托管信令”的体验参照 |
| **Moonlight/Sunshine Web** | MoonlightWeb 自述 LAN Wi-Fi <20ms glass-to-glass、互联网约 25ms（第三方社区自述，未独立验证）[第三方社区](https://github.com/linckosz/moonlight-web)；voxl 中 Sunshine→Moonlight 原生客户端 LAN 滚动 28.3fps/88/115ms（无 GPU VM、默认参数，不代表 Web 客户端）[第三方自测](https://github.com/shuv1337/voxl) | 社区 Web 项目自行配置 HTTPS；moonlight-web-stream 可由反向代理做认证；STUN/TURN 自备 [第三方社区](https://github.com/MrCreativ3001/moonlight-web-stream) | 中高：Sunshine 配对/主机 + 社区 Web 服务 + HTTPS/TURN/反向代理 | WebRTC+WebCodecs 低延迟网关架构可参考；游戏协议与 lrc 不同，GPL-3.0 |

### 1.3 对比结论与证据缺口

- **成熟度排序（工程可用性）**：Guacamole（企业网关，功能/认证最全，但重）> KasmVNC/Selkies（Linux 桌面体验最好，浏览器端最完整）> noVNC（最轻，但能力与性能最弱）> 社区 Moonlight Web（游戏低延迟，面向 Sunshine 生态）> RustDesk Web（控制端可用，受 Server Pro 约束）> Chrome Remote Desktop（开箱即用但不可控、不可自托管）。
- **清晰度**：KasmVNC 提供 QOI 无损（LAN）与 WebP/JPEG；Selkies 提供 4:4:4（两端支持时）和 MJPEG 兜底；Guacamole 以 PNG/JPEG/WebP 图层指令为主；noVNC 取决于 VNC 服务端编码。lrc 块模式本身就有逐块无损/JPEG 分流，清晰度策略与浏览器 Canvas 兼容。
- **实测口径限制**：voxl 的对比是竞品自测 [第三方自测](https://github.com/shuv1337/voxl)：16 vCPU AMD EPYC 9334 VM、无 GPU、2560×1600 Xvfb 桌面、原生解码客户端读取画面中的像素标记；KasmVNC 1.4.0（60fps 上限、JPEG/WebP q8–9、视频模式），selkies 叠加 picom，noVNC 经 x11vnc（基准作者注明 x11vnc 轮询限制在 6–8fps）；测试用 TCP 代理/tc netem 限速，未模拟丢包，也没有浏览器解码。**不能直接外推为 lrc 浏览器路径的性能预期。**
- **KasmVNC 版本差异**：最新稳定版为 v1.5.2（2026-10-24）[官方 release](https://github.com/kasmtech/KasmVNC/releases/tag/v1.5.2)；1.5.2 服务端文档仍称 WebRTC UDP 为 Experimental 且不支持 TURN，而 GitHub master README 列出 TURN 中继与 WebCodecs H.264/H.265/AV1。本文按“能力取决于版本”处理，落地前以目标发布版实测为准。
- **未找到**：Guacamole、Chrome Remote Desktop、RustDesk Web 的官方或可复现独立延迟/帧率数据；所有方案在同一浏览器、同一网络、同一桌面负载下的横向实测。

---

## 2. 关键技术拆解

### 2.1 传输：WSS、WebRTC、WebTransport

| 传输 | 浏览器支持（2026-12-17） | 特性 | 对 lrc 的含义 |
|---|---|---|---|
| **HTTPS + WSS** | 所有现代浏览器；noVNC 最低 Chrome 89/Firefox 89/Safari 15 等 [官方](https://github.com/novnc/noVNC/blob/master/README.md) | 基于 TCP 的可靠有序流，经过代理/防火墙最容易；存在队头阻塞 | **MVP 唯一必选传输**。lrc v2 规范把 TCP 定位为受限网络兜底并允许降到 30fps，且 TCP 下媒体仍按 1155B 分片、不启用 CC [lrc 仓库](../spec/REALTIME-MEDIA.md)；因此 WSS 阶段以块模式、30fps 目标为合理上限 |
| **WebRTC（DataChannel/媒体轨）** | Widely Available since 2022-07-15；Chrome 56、Edge 79、Firefox 22、Safari 11 起 [官方](https://web-platform-dx.github.io/web-features-explorer/features/webrtc/) | 基于 UDP/ICE/DTLS/SCTP；`RTCDataChannel` 默认有序，可设置最大重传次数（`maxRetransmits`）等参数 [MDN](https://developer.mozilla.org/en-US/docs/Web/API/RTCDataChannel)；需要 STUN/TURN 与信令 | 兼容性最好、适合 P2P 或需要成熟弱网栈时；代价是 ICE/TURN 基础设施与 SDP 信令复杂度。RustDesk 1.5.0 用 WebRTC DataChannel 承载自有协议 [官方](https://rustdesk.com/blog/rustdesk-1-5-0-webrtc-qos/)，可作先例 |
| **WebTransport（HTTP/3）** | Chrome 97（2022-01-04）、Firefox 114（2023-06-06）、Safari 26.4（2026-03-24）；Baseline 2026 newly available；**仅安全上下文** [官方](https://web-platform-dx.github.io/web-features-explorer/features/webtransport/) [MDN](https://developer.mozilla.org/en-US/docs/Web/API/WebTransport_API) | HTTP/3 之上的多条流 + 不可靠数据报；支持乱序与类似 UDP 的 datagram [MDN](https://developer.mozilla.org/en-US/docs/Web/API/WebTransport_API) | lrc 原生网关的**首选长期传输**：网关自己就是 HTTP/3 服务端，datagram 可一一映射 lrc v2 媒体包/FEC/反馈，控制走可靠流；需要暴露 UDP/HTTP3，且 Safari 支持很新。若 UDP 被网络封禁则回退 WSS |
| **lrc 现有 relay/direct UDP** | 浏览器不直接支持 UDP socket | lrc-relay 是自研 UDP 信令/中继；当前 relay 媒体为明文 [lrc 仓库](../spec/PROTOCOL.md) | 只能用于**网关↔host**这一段（网关实现 lrc-udp），不能直接给浏览器；`direct_udp/relay_udp`、`tcp`、`ssh_tunnel` 已出现在账号 Grant 中 [lrc 仓库](../spec/PROTOCOL.md) |

> 运维提示：现有 VPS 部署记录过“入站 UDP 全部不通、需在云安全组放行 UDP 7801” [lrc 仓库](../docs/VPS-DEPLOY.md)。若后续上 WebTransport/relay_udp，UDP 端口规划必须与安全组一起设计；WSS 则只需 443。

### 2.2 浏览器解码：Canvas、WebCodecs、WASM zstd/ffmpeg

| 数据/场景 | 推荐浏览器技术 | 关键事实与来源 | 备注 |
|---|---|---|---|
| **块模式 LOSSLESS**（zstd + 左预测/调色板） | WASM zstd 解压 + JS 解包 + Canvas/WebGL 绘制 | `DecompressionStream("zstd")` 在 Chrome/Safari 不支持、Firefox 138 仅 pref 后 [MDN BCD](https://github.com/mdn/browser-compat-data/blob/main/api/DecompressionStream.json)；zstd-wasm 第三方 benchmark 解码 522.6 MiB/s（Chromium 159、4 vCPU、Silesia 6 文件）[第三方](https://github.com/shiguredo/zstd-rs) | lrc 无损块有 4 种 mode（predict/raw/palette8/palette4）+ 5B 头 [lrc 仓库](../crates/lrc-codec/src/lib.rs)；前端需按 lrc-codec 精确实现解包，WASM 只负责 zstd 解压 |
| **块模式 JPEG** | 浏览器原生 JPEG 解码（如 `createImageBitmap`） | lrc JPEG 块头为 quality+w+h+JPEG 字节 [lrc 仓库](../crates/lrc-codec/src/lib.rs) | 无需 WASM；注意 64×64 小块解码与贴图开销，可批量提交 |
| **块模式 RAW** | `ImageData`/`putImageData` 或 WebGL 纹理 | lrc RAW 为 BGRA [lrc 仓库](../spec/PROTOCOL.md) | 注意 R/B 交换与 alpha |
| **整帧视频 H.264/HEVC**（VideoAu） | **WebCodecs `VideoDecoder`** | WebCodecs 支持版本见 §0；AVC/HEVC 注册均支持 Annex B 访问单元，也支持带 description 的 avc/hevc 格式 [AVC 注册](https://www.w3.org/TR/webcodecs-avc-codec-registration/) [HEVC 注册](https://www.w3.org/TR/webcodecs-hevc-codec-registration/)；WebCodecs 接口（如 AudioDecoder）带 SecureContext [W3C](https://w3c.github.io/webcodecs/) | lrc VideoAu 是带 AUD 的 Annex B 访问单元、每消息一个 AU [lrc 仓库](../crates/lrc-video/src/ffmpeg.rs)；需运行时用 `VideoDecoder.isConfigSupported()` 探测 H.264/HEVC 支持，H.264 保底，HEVC 视浏览器/系统硬解而定；WebCodecs 不在 Firefox Android 支持 [官方](https://web-platform-dx.github.io/web-features-explorer/features/webcodecs/) |
| **音频 Opus**（AudioFrame） | WebCodecs `AudioDecoder` 或 WASM Opus + Web Audio | `AudioDecoder` 属 Limited availability 且需安全上下文 [MDN](https://developer.mozilla.org/en-US/docs/Web/API/AudioDecoder)；lrc 音频包是“一包一 Ogg 页”（20ms 一页）[lrc 仓库](../crates/lrc-audio/src/lib.rs) | WebCodecs 音频需要裸 Opus 包，网关/前端需拆 Ogg 页；lrc 音频目前仅 Windows 回环 [lrc 仓库](../crates/lrc-audio/src/lib.rs)。MVP 不做 |
| **非实时转码/兜底** | ffmpeg.wasm（WASM） | 官方 benchmark：原生 5.2s，单线程 128.8s（0.04x），多线程 60.4s（0.08x）[官方](https://ffmpegwasm.netlify.app/docs/performance/)；FAQ 称 WASM“a lot slower than native”，多线程约 2x 但更耗内存/CPU [官方](https://ffmpegwasm.netlify.app/docs/faq/)；多线程依赖 SharedArrayBuffer，需安全上下文+跨源隔离 [MDN](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/SharedArrayBuffer) | **不用于实时视频解码**；只考虑离线导出/异常格式兜底。缺少 WebCodecs 时退回 lrc 块模式即可 |

补充：无论 WASM zstd 还是 WebCodecs，都必须先满足安全上下文（HTTPS）；zstd-wasm 的具体 npm 包许可证需在选型时复核（例如 [bokuweb/zstd-wasm](https://github.com/bokuweb/zstd-wasm)）。

### 2.3 输入、剪贴板、音频、文件

- **输入映射**：lrc 的 `InputEvent` 只有 MouseMove（绝对坐标）、MouseButton、Wheel、Key（scancode+extended）、KeyUnicode 五种 [lrc 仓库](../spec/PROTOCOL.md) [input.rs](../crates/lrc-proto/src/input.rs)。浏览器侧把 pointer 事件换算到远程视口像素坐标发 MouseMove/MouseButton，滚轮发 Wheel；键盘把 `KeyboardEvent.code` 映射为 PC scancode 发 Key，IME 组合输入用 KeyUnicode。坐标统一由网关换算到 host 视口坐标（host 注入前加 origin）。
- **相对鼠标/游戏模式缺口**：lrc 协议暂无相对位移事件；浏览器 Pointer Lock 可提供 movementX/Y，但要支持 FPS 类场景需先扩展协议（KasmVNC 1.5.0 已提供相对鼠标模式 [官方](https://docs.kasmvnc.com/docs/release_notes/1.5.0)）。
- **浏览器快捷键限制**：浏览器会拦截 Ctrl+W/Ctrl+T/Cmd+Q 等系统快捷键；Keyboard Lock API 可捕获部分按键但需安全上下文且非所有浏览器/平台可用 [MDN](https://developer.mozilla.org/en-US/docs/Web/API/Keyboard/lock)（moonlight-web-stream 也把 Keyboard Lock 列为需 HTTPS 的限制 [第三方社区](https://github.com/MrCreativ3001/moonlight-web-stream)）。前端需提供虚拟功能键/组合键面板（参考 KasmVNC 控制面板）。
- **剪贴板**：lrc 仅支持 UTF-8 文本（上限 256 KiB、SET/REQUEST、回声抑制），双方都声明 CLIPBOARD 位才启用 [lrc 仓库](../spec/PROTOCOL.md)。浏览器 Async Clipboard API 需要在安全上下文中且满足用户授权条件 [MDN](https://developer.mozilla.org/en-US/docs/Web/API/Clipboard_API)；读取通常需要用户手势/权限提示。lrc 剪贴板 crate 目前仅 Windows 实现，其它平台为 stub [lrc 仓库](../crates/lrc-clipboard/src/lib.rs)。图片/文件剪贴板 lrc 不支持。
- **音频**：lrc 音频为被控端系统回环（非麦克风）、Opus 48kHz/2ch/20ms、Windows only [lrc 仓库](../crates/lrc-audio/src/lib.rs) [lrc 仓库](../spec/PROTOCOL.md)。浏览器自动播放策略要求用户交互后才能启动音频，且需拆 Ogg 页；适合放到 MVP 之后。
- **文件传输**：lrc 协议没有文件传输消息（见协议消息表 [lrc 仓库](../spec/PROTOCOL.md)）；如产品需要，建议网关提供独立 HTTPS 上传/下载通道，而不是塞进远程控制协议。Selkies/Guacamole/RustDesk Web 的文件能力来自各自协议，lrc 不能直接获得。
- **多屏/窗口**：lrc 已有 DisplayList/SelectDisplay、WindowList/SelectWindow/CaptureRect（C1–C7）、FrameRate 提示 [lrc 仓库](../spec/CAPABILITIES.md)；窗口模式 v1 只用块模式，正好可由浏览器块解码承载，可在 MVP 作为可选 UI 暴露。

### 2.4 认证与 TLS 边界

1. **浏览器侧安全上下文是硬要求**：WebCodecs（如 AudioDecoder）、WebTransport、Clipboard API、Keyboard Lock 均要求 HTTPS/安全上下文 [W3C](https://w3c.github.io/webcodecs/) [MDN](https://developer.mozilla.org/en-US/docs/Web/API/WebTransport_API) [MDN](https://developer.mozilla.org/en-US/docs/Web/API/Clipboard_API) [MDN](https://developer.mozilla.org/en-US/docs/Web/API/Keyboard/lock)。因此 Web 入口从第一天起就必须有可信 TLS 证书（可复用现有 nginx 证书体系 [lrc 仓库](../docs/PERSONAL-DIRECTORY-DEPLOY.md)）。
2. **lrc 现有认证模型**：旧密码模式用 HMAC-SHA256(password, nonce_c||nonce_s) 挑战应答；账号模式由目录服务通过 HTTPS 下发一次性 Grant（id、secret、signal、room、tcp、tunnel、ttl），两端用短期 secret 做双向 HMAC 证明 [lrc 仓库](../spec/PROTOCOL.md) [lrc 仓库](../docs/SPEC-PERSONAL-REMOTE.md)。账号密码只在目录登录时出现，不进入被控/主控进程。
3. **lrc 媒体当前不加密**：v1 relay 媒体为明文，仅 HMAC 做身份认证；v2 media packet/feedback 也是明文，`MEDIA_ENCRYPTION` 在 v2.0 必须为 0，协议文档明确“对外发布前需补加密” [lrc 仓库](../spec/PROTOCOL.md) [lrc 仓库](../spec/REALTIME-MEDIA.md)。**因此不能把 lrc-host 的裸 TCP 端口直接暴露给浏览器或公网**；浏览器↔网关用 HTTPS/WSS，网关↔host 必须在同机/同 LAN 回环、SSH 隧道（Grant 已有 `tunnel`/ssh_tunnel 路由）或 WireGuard/Tailscale 等加密通道内；若要把网关部署在公网 VPS 并直连 host 的公网 `tcp` 入口，应先补 lrc 媒体加密（或在 SSH 隧道内承载）。
4. **Web 网关认证设计建议**：浏览器只登录网关（复用 lrc 账号目录，由网关服务端换取短期 Grant；或独立模式输入 host 密码后由网关做 HMAC），**不把 Grant secret、host 密码、目录 token 下发给 JS**；会话用 `HttpOnly; Secure; SameSite` Cookie，WSS 升级校验 Origin/CSRF token，登录限流，TLS 终止在 nginx 或网关自身；HostCaps 带 VIEW_ONLY 时禁用输入并拒绝发送 InputEvent [lrc 仓库](../spec/CAPABILITIES.md)。
5. **对照**：KasmVNC 用 HTTPS Basic Auth [官方](https://docs.kasmvnc.com/docs/1.5.2/serverside)；Guacamole 用可插拔认证扩展+反向代理 TLS [官方](https://github.com/apache/guacamole-manual/blob/main/src/reverse-proxy.md)；Selkies 用 Basic Auth/secure token+TLS [官方](https://docs.selkies.io/latest/)；RustDesk Web 用 WSS 反代/Server Pro [官方](https://rustdesk.com/blog/rustdesk-web-client-v2-preview/)；CRD 用 Google 账号 [官方](https://support.google.com/chrome/answer/1649523?hl=en)。lrc 的原生入口应复用 lrc 目录，而不是另造一套账号。

---

## 3. 对 lrc 的选型建议

### 3.1 “包装现成方案” vs “lrc 原生 Web 入口”

| 维度 | 包装现成方案（noVNC/KasmVNC/Guacamole/Selkies） | **lrc 原生 Web 入口（Rust 网关 + 浏览器前端）** |
|---|---|---|
| 与 lrc-host 的关系 | 不能复用；需另装 VNC/RDP/串流服务端，形成双采集、双编码 | 网关作为 lrc 控制端复用 `lrc-proto`/`lrc-transport`，host 可保持现有实现，无需 VNC/RDP |
| Windows 主机 | noVNC 需另装 Windows VNC 服务；KasmVNC/Selkies 不支持 Windows；Guacamole 需 Windows RDP/VNC（可能改变交互会话） | Windows/Linux 同一 host 协议；lrc 已有 DXGI/X11 采集与输入回放 |
| 带宽与体验 | 方案各有定位；voxl 第三方中 noVNC（配 x11vnc）LAN 滚动 6.7fps [第三方自测](https://github.com/shuv1337/voxl)；KasmVNC/Selkies 表现好但 Linux-only | 直接延续零变化零发送与逐块无损/JPEG：静止 0 B/s、打字 16.8 kbps、滚动 2.4 Mbps 等现有特征可保留（浏览器侧仍需实测）[lrc 仓库](../README.md) |
| 账号/设备/权限 | 需另建认证、设备列表、权限；与 lrc 目录/账号割裂 | 复用目录登录、设备列表、短期 Grant、VIEW_ONLY、占用状态 [lrc 仓库](../docs/SPEC-PERSONAL-REMOTE.md) |
| 浏览器能力 | 现成前端成熟（多屏/剪贴板/音频/文件/移动端），但能力受上游路线限制 | 需自研块解码、输入映射、WASM zstd 与前端 UI；但能力与演进节奏自控 |
| 性能上限与演进 | 受现成协议与实现约束；升级依赖上游 | 可自主演进：WebCodecs H.264 → WebTransport/WebRTC；可继续用 lrc-relay 做网关↔host |
| 许可与供应链 | noVNC MPL-2.0、KasmVNC GPL-2.0、Selkies MPL-2.0、Guacamole Apache-2.0、RustDesk Web 属 Server Pro | 自有代码 + 谨慎选择 WASM 依赖许可 |
| 适合场景 | 临时验证；仅有 Linux 桌面或已有 VNC/RDP 资产 | **lrc 产品化 Web 入口（推荐）** |

### 3.2 推荐与理由

**推荐：lrc 原生 Web 入口（方案 B）为主线；包装 noVNC/KasmVNC/Guacamole 不作为产品方案。**

1. **唯一能复用 lrc 核心价值的路线**：lrc 的差异化是零变化零发送、块级无损/JPEG 分流、以及同一账号的设备目录。包装方案会引入第三套抓屏/编码和独立认证，既丢优势又增加运维面。
2. **跨 Windows/Linux**：KasmVNC/Selkies 是 Linux 专用，noVNC/Guacamole 在 Windows 上都要额外 VNC/RDP 服务；只有 lrc 原生入口能同时覆盖 lrc 的 Windows 与 Linux 被控端。
3. **与浏览器能力匹配**：块模式在 Canvas 上逐块更新，zstd-wasm 吞吐足以处理 64×64 小块，JPEG 可原生解码；后续视频可接 WebCodecs，不需要浏览器端维护第二套采集/编码栈。
4. **账号/安全一致**：复用现有 HTTPS 目录、短期 Grant、HMAC 与设备列表，浏览器永远拿不到 host 密码或长期凭据；VIEW_ONLY 等能力可直接沿用。
5. **演进空间**：网关可在不改 host 协议的前提下，先在 WSS 上交付块模式 MVP，再逐步接入 v2 媒体、WebCodecs 视频与 WebTransport/WebRTC；若未来需要 P2P，也可复用目录的 signal/room 与 lrc-relay 思路。

### 3.3 目标架构与部署形态

```text
浏览器 SPA（Canvas/WebGL 分块绘制 + WASM zstd + 可选 WebCodecs/Web Audio）
   │  HTTPS + WSS（MVP：控制 + 块帧；后续 WebTransport / WebRTC）
   ▼
lrc-web 网关（建议新增 Rust crate/二进制；暂名）
   ├─ 静态前端、登录代理、设备列表（复用目录 HTTPS API）
   ├─ lrc 控制端协议栈：lrc-proto + lrc-transport（后续 lrc-media/lrc-udp）
   │    握手/HMAC → ClientCaps/HostCaps → 输入/剪贴板/窗口/显示
   └─ 帧适配：VideoFrame/VideoAu/AudioFrame ↔ 浏览器二进制帧（最新帧优先、背压丢弃）
   ▼
lrc-host（现有 Windows/Linux 被控端：采集、编码、输入注入；MVP 不改 host）
```

- **网关是“控制端”而不是新被控端**：它走与 `lrc-client` 相同的握手/Caps/输入协议，浏览器只和网关说更简单的私有协议（控制 JSON/二进制 + 媒体二进制）。这样 HMAC、目录 secret、host 密码都留在网关侧，前端无需实现 lrc 握手。
- **MVP 协商策略（v1 块模式）**：网关以 lrc v1 建连，ClientCaps 声明 LOSSLESS/JPEG/RAW、KEYBOARD、IME、CLIPBOARD、FRAME_RATE_HINT，以及可选的 WINDOW_MODE/MULTI_DISPLAY；**不声明 VIDEO_H264/HEVC、AUDIO_OPUS**，host 因此只跑块模式、不启动视频/音频 [lrc 仓库](../spec/CAPABILITIES.md)。v1 路径按 host 的 v1 帧率设置（CLI 默认 30fps）[lrc 仓库](../crates/lrc-host/src/cli.rs)；v2 虽已默认，但其 TCP 兜底在规范中允许降到 30fps [lrc 仓库](../spec/REALTIME-MEDIA.md)，所以浏览器 WSS 阶段不必强行上 v2。
- **部署形态**：
  1. **与 host 同机/同 LAN（MVP 首选）**：网关只监听回环/内网，TLS 可由网关自身或本机反向代理提供；远程访问经 WireGuard/Tailscale/SSH 隧道进入内网。链路最短，网关↔host 明文媒体不离开受信主机/局域网。
  2. **与目录/VPS 同机（目标形态）**：复用现有 nginx TLS 与目录服务 [lrc 仓库](../docs/PERSONAL-DIRECTORY-DEPLOY.md)；浏览器登录后网关取 Grant，经 Grant 的 `tcp` 或 `tunnel`（SSH 隧道）连 host。若只能走公网明文 TCP，应等 lrc 媒体加密落地（[v2.1 预留](../spec/REALTIME-MEDIA.md)）或强制 SSH 隧道；同时规划 UDP 端口/安全组（见 §2.1 的 VPS UDP 提示）。
  3. **把 Web 服务嵌进 lrc-host**：不推荐。TLS、HTTP/WS、会话、浏览器兼容与安全边界会侵入 host 单流实现，后续 WebTransport/WebRTC 演进也更困难。
- **为何不让浏览器直连 lrc-host**：浏览器不能直接收发 lrc 的 TCP 长度前缀/UDP 协议，也无法做 HMAC 以外的媒体保护；直连会把 host 暴露到公网并绕开目录授权。网关层是必要的隔离与适配层。

### 3.4 lrc 协议 → 浏览器映射

| 浏览器侧 | lrc 消息/能力 | 网关/前端处理 | MVP |
|---|---|---|---|
| 画面分块 | `VideoFrame`（LOSSLESS/JPEG/RAW）[lrc 仓库](../spec/PROTOCOL.md) | 网关转二进制帧；前端逐块解压/解码后绘制到 Canvas/WebGL；FULL 帧重建整屏，后续帧局部更新 | ✅ |
| 光标 | `CursorShape`/`CursorPos` | 前端 CSS cursor 或 canvas 叠加；隐藏/热点处理 | ✅ |
| 整帧视频 | `VideoAu`（H.264/HEVC） | 网关按 Annex B AU 转发；前端 WebCodecs `VideoDecoder`，能力探测失败则退回块模式 | 后续 |
| 输入 | `InputEvent`（Move/Button/Wheel/Key/KeyUnicode） | 前端采集 pointer/key/composition 事件；网关映射 scancode 与视口坐标 | ✅ |
| 剪贴板 | `Clipboard` 0x37（文本，双向） | 网关校验双方 CLIPBOARD 能力；前端用 Clipboard API 并处理授权/手势 | ✅（host 支持时） |
| 显示器/窗口 | `DisplayList`/`SelectDisplay`、`WindowList`/`SelectWindow`/`CaptureRect` | 前端提供显示器/窗口下拉；遵守 C1–C7 顺序与节流 | ✅（可选 UI） |
| 帧率/只读 | `FrameRate`、HostCaps `VIEW_ONLY` | 前端按刷新节奏发 FrameRate；VIEW_ONLY 禁用输入并把输入事件丢弃在网关 | ✅ |
| 能力协商 | `ClientCaps`/`HostCaps`（v1）；`MediaCaps`（v2） | 网关根据浏览器能力探测结果填写，不声明浏览器做不到的编码/音频 | ✅ |
| 音频 | `AudioFrame`（Opus Ogg 页） | 需拆 Ogg 页后走 AudioDecoder/WASM + Web Audio；注意自动播放策略与 Windows-only | 后续 |
| v2 媒体/v2 反馈 | `MediaCaps`、MEDIA_VIDEO/PATCH/FEC/FEEDBACK、ClockSync | P3 在 WebTransport/WebRTC 不可靠数据报上承载；WSS 阶段不启用 v2 媒体 | 后续 |
| 重连/满帧 | `RequestFull`、目录授权与会话占用 | 断线重连沿用短期 Grant/HMAC 逻辑；host 单会话占用时给出明确提示 | ✅ |

---

## 4. MVP 范围、演进与风险

### 4.1 建议阶段划分

| 阶段 | 范围 | 明确不做 | 退出条件（建议） |
|---|---|---|---|
| **P0 技术打通** | 新网关最小实现 + WSS + 静态前端；密码模式或账号模式连 host；解块/绘屏/光标/键鼠；RequestFull | 多用户、完整 UI、音频/视频、移动端 | 浏览器画面与同机 lrc-client 截图一致；键鼠可操作；断线错误可见 |
| **P1 MVP** | 目录账号登录 + 设备列表 + Grant；HTTPS 反代；块模式 + 光标 + 文本剪贴板 + 显示器/窗口切换 + FrameRate + VIEW_ONLY + 断线重连；TLS 与 Cookie/Origin 防护 | 音频、视频、文件传输、相对鼠标、P2P | 日常办公/文字/浏览场景可用；静止时屏幕帧不产生额外流量；录屏验证 v1 默认 30fps 行为符合预期 |
| **P2 体验补齐** | WebCodecs H.264（VideoAu Annex B，能力探测失败退块模式）；音频（拆 Ogg 页）；相对鼠标/指针锁定（需协议扩展）；移动端触控优化；面板内“浏览器打开”入口 | 4:4:4/HDR/高刷新率（视 lrc 后续能力） | 视频场景清晰度/流量优于块模式；浏览器 CPU 可接受；无 WebCodecs 浏览器不黑屏 |
| **P3 传输升级** | 浏览器侧 WebTransport（HTTP/3 数据报+流）或 WebRTC DataChannel；承载 lrc v2 媒体/FEC/反馈；WSS 自动回退；网关↔host 复用 direct_udp/relay_udp 或 tcp/tunnel | 全量重写 lrc 协议；替换原生客户端 | 60fps 目标（[账号规格](../docs/SPEC-PERSONAL-REMOTE.md)）下帧间隔/延迟优于 P1；弱网丢包不阻塞输入；无 WebTransport 浏览器仍可用 WSS |

### 4.2 验收与度量建议（本报告建议，非外部数据）

- **正确性**：用 lrc-bench 的真实桌面帧或固定截图集，对同一画面分别走 lrc-client 与浏览器，逐像素/分块比对（无损块必须精确一致；JPEG 允许有损误差）；覆盖 predictor/raw/palette8/palette4 四种无损模式、JPEG、RAW 与窗口模式。
- **带宽**：沿用 lrc 的 host `--stats` 统计，对比同场景基线（静止 0 B/s、打字 16.8 kbps、滚动 2.4 Mbps [lrc 仓库](../README.md)）；WSS 封装与保活带来的额外字节需单独计量。
- **延迟**：浏览器记录 pointer/key 事件时间戳到 canvas 更新的时间，与同网络 lrc-client 同场景对比，报告 p50/p95；具体阈值在 P0 实测后再定。注意 voxl 的毫秒数是外部环境数据，不能当 lrc 验收线。
- **稳定性与安全**：断网/刷新/切换显示器/窗口最小化恢复；TLS 证书、Cookie 属性、Origin 校验、登录限流、VIEW_ONLY、目录撤销后会话失效；日志与前端不得出现 secret/密码。

### 4.3 风险与缓解

| 风险 | 依据 | 影响 | 缓解 |
|---|---|---|---|
| WSS/TCP 队头阻塞与 v2 TCP 30fps 限制 | lrc v2 规范将 TCP 定为兜底并允许降到 30fps，TCP 媒体不启用 CC [lrc 仓库](../spec/REALTIME-MEDIA.md) | MVP 难达 60fps；弱网体验受限 | MVP 明确定位 30fps 块模式；P3 上 WebTransport/WebRTC；保持输入走独立低延迟通道 |
| 网关↔host 明文媒体 | relay/v2 媒体明文，v2.0 禁止加密位 [lrc 仓库](../spec/PROTOCOL.md) | 公网部署会泄露屏幕与输入 | 网关与 host 同机/同 LAN，或 SSH 隧道/WireGuard；公网网关直连前先补媒体加密 |
| 浏览器能力碎片化 | WebCodecs 的 Firefox Android 缺失、Safari 26 才支持；WebTransport Safari 26.4 才支持；zstd 不在 Compression Streams [官方](https://web-platform-dx.github.io/web-features-explorer/features/webcodecs/) [MDN BCD](https://github.com/mdn/browser-compat-data/blob/main/api/DecompressionStream.json) | 部分浏览器黑屏或功能缺失 | 运行时能力探测；H.264 与块模式双保底；zstd 走 WASM；WSS 保底 |
| 音频/剪贴板平台差异 | lrc 音频与剪贴板仅 Windows；音频为 Ogg 页，浏览器 AudioDecoder 仅 Limited availability [lrc 仓库](../crates/lrc-audio/src/lib.rs) [MDN](https://developer.mozilla.org/en-US/docs/Web/API/AudioDecoder) | Linux host 无音频/剪贴板；浏览器自动播放/剪贴板授权拦截 | 只在 HostCaps 声明且浏览器能力满足时启用；MVP 后置；UI 明确授权提示 |
| 协议能力缺口（文件、相对鼠标、触摸） | lrc 消息表无文件传输；InputEvent 无相对位移 [lrc 仓库](../spec/PROTOCOL.md) | 与消费级远控/游戏场景体验有差距 | 文件走独立 HTTPS 通道；相对鼠标作为协议增量提案走 CAPABILITIES/向量流程；触摸映射为鼠标+虚拟键盘先满足基本使用 |
| 自研前端与网关维护成本 | 需要块解码、WASM、重连、UI 等多块工作 | 排期与质量风险 | 协议/编解码复用 Rust crate，前端保持小依赖；用 conformance 向量与逐像素回归守住正确性 |
| 安全暴露面 | Web 入口直接面向公网；lrc 账号目录已有 TLS 与短期 Grant 机制 [lrc 仓库](../docs/SPEC-PERSONAL-REMOTE.md) | 暴力破解、会话劫持、XSS/CSRF | 复用目录与 nginx TLS；HttpOnly/Secure/SameSite Cookie + Origin 校验 + CSP + 限流；最小权限与审计；不在前端保存长期凭据 |
| UDP 不可用/端口受限 | VPS 运维记录曾出现入站 UDP 全部不通需安全组放行 [lrc 仓库](../docs/VPS-DEPLOY.md) | WebTransport/WebRTC/relay_udp 无法建连 | 传输探测与自动回退 WSS；部署清单纳入 UDP 放行与回退验证 |

### 4.4 不确定点与后续验证

1. **KasmVNC 版本口径不一致**：1.5.2 文档与 master README 对 WebRTC/TURN/WebCodecs 的描述不同，相关能力需在选定版本上实测。
2. **外部性能数据多为主观/竞品自测**：voxl 是竞品自测、无 GPU VM、原生客户端解码；Selkies/KasmVNC/MoonlightWeb 的帧率/延迟数字含厂商或社区自述。落地前应在相同浏览器、相同网络、Windows 与 Linux host 上做自己的 A/B 实测（含浏览器侧 CPU/内存/解码耗时）。
3. **Chrome Remote Desktop 的官方能力矩阵未取全**：帮助页抓取时正文被页面样式截断，本文仅采用官方标题/搜索摘要与 Chromium 源码可确认的 WebRTC、端口信息；其音频/剪贴板/文件能力未找到官方完整说明，标为未找到/第三方。
4. **Guacamole、RustDesk Web、CRD 缺少公开可复现的延迟/清晰度基准**：本文不对三者给出量化排名。
5. **浏览器快照时效**：WebCodecs/WebTransport/Compression Streams 的支持仍在变化（2026-12-17 查询）；实现时应以目标浏览器版本重新探测，而不是依赖本文快照。
6. **lrc 侧前提**：本文按当前仓库实现描述（v2 媒体默认、v1 兼容、音频/剪贴板 Windows-only、媒体明文、TCP 兜底 30fps）；若 v2 媒体加密、Web 适配或 Linux 音频/剪贴板落地，需同步更新本文与接口设计。

---

## 5. 参考文献

> 访问日期均为 2026-12-17；括号内为证据类型。

**浏览器方案与官方文档**
- noVNC README（官方）：https://github.com/novnc/noVNC/blob/master/README.md
- noVNC Releases（官方）：https://github.com/novnc/noVNC/releases
- noVNC audio issue #302（官方仓库 issue）：https://github.com/novnc/noVNC/issues/302
- noVNC file transfer issue #169（官方仓库 issue）：https://github.com/novnc/noVNC/issues/169
- noVNC audio PR #2107（官方仓库 PR）：https://github.com/novnc/noVNC/pull/2107
- KasmVNC 文档（官方）：https://docs.kasmvnc.com/
- KasmVNC 1.5.2 Server Side（官方）：https://docs.kasmvnc.com/docs/1.5.2/serverside
- KasmVNC 1.5.2 Configuration（官方）：https://docs.kasmvnc.com/docs/1.5.2/configuration
- KasmVNC 1.5.0 Release Notes（官方）：https://docs.kasmvnc.com/docs/release_notes/1.5.0
- KasmVNC 1.4.0 Release Notes（官方）：https://docs.kasmvnc.com/docs/release_notes/1.4.0
- KasmVNC GitHub（官方）：https://github.com/kasmtech/KasmVNC
- KasmVNC v1.5.2 Release（官方）：https://github.com/kasmtech/KasmVNC/releases/tag/v1.5.2
- KasmVNC audio issue #130（官方仓库 issue）：https://github.com/kasmtech/KasmVNC/issues/130
- LinuxServer KasmVNC Base Images（第三方包装文档）：https://docs.linuxserver.io/images/docker-baseimage-kasmvnc/
- Selkies 文档（官方）：https://docs.selkies.io/latest/
- Selkies GitHub（官方）：https://github.com/selkies-project/selkies
- Apache Guacamole 首页（官方）：https://guacamole.apache.org/
- Guacamole 架构（官方）：https://guacamole.apache.org/doc/gug/guacamole-architecture.html
- Guacamole 简介（官方）：https://guacamole.apache.org/doc/gug/introduction.html
- Guacamole 协议（官方）：https://guacamole.apache.org/doc/gug/guacamole-protocol.html
- Guacamole 配置（官方）：https://guacamole.apache.org/doc/gug/configuring-guacamole.html
- Guacamole 使用（官方）：https://guacamole.apache.org/doc/gug/using-guacamole.html
- Guacamole common-js（官方）：https://guacamole.apache.org/doc/gug/guacamole-common-js.html
- Guacamole 反向代理/SSL 终止（官方）：https://github.com/apache/guacamole-manual/blob/main/src/reverse-proxy.md
- RustDesk Web Client V2 预览（官方）：https://rustdesk.com/blog/rustdesk-web-client-v2-preview/
- RustDesk 1.5.0 WebRTC/QoS（官方）：https://rustdesk.com/blog/rustdesk-1-5-0-webrtc-qos/
- RustDesk Web Client 第三方 wiki（第三方）：https://github.com/marcpope/cortendesk/wiki/Web-Client
- Chrome Remote Desktop 网络指南（官方）：https://support.google.com/chrome/a/answer/16364503?hl=en
- Chrome Remote Desktop 使用帮助（官方）：https://support.google.com/chrome/answer/1649523?hl=en
- Chromium Remoting 源码注释（官方）：https://chromium.googlesource.com/chromium/src/+/2bc771681e3200fa3b5a30aa0c844d735a51fef2/remoting/protocol/stream_packet_socket.cc
- Chrome Remote Desktop 文件传输第三方教程（第三方）：https://tsplus.net/zh_tw/how-to-transfer-files-using-chrome-remote-desktop/
- Moonlight 官网与客户端列表（官方）：https://moonlight-stream.org/
- Sunshine GitHub（官方）：https://github.com/LizardByte/Sunshine
- moonlight-web-stream（第三方社区）：https://github.com/MrCreativ3001/moonlight-web-stream
- MoonlightWeb（第三方社区）：https://github.com/linckosz/moonlight-web

**Web 平台、标准与浏览器兼容性**
- WebCodecs 浏览器支持（Web Platform DX）：https://web-platform-dx.github.io/web-features-explorer/features/webcodecs/
- WebTransport 浏览器支持（Web Platform DX）：https://web-platform-dx.github.io/web-features-explorer/features/webtransport/
- WebRTC 浏览器支持（Web Platform DX）：https://web-platform-dx.github.io/web-features-explorer/features/webrtc/
- WebCodecs 规范（W3C）：https://w3c.github.io/webcodecs/
- WebCodecs Codec Registry（W3C）：https://www.w3.org/TR/webcodecs-codec-registry/
- AVC WebCodecs Registration（W3C）：https://www.w3.org/TR/webcodecs-avc-codec-registration/
- HEVC WebCodecs Registration（W3C）：https://www.w3.org/TR/webcodecs-hevc-codec-registration/
- WebTransport API（MDN）：https://developer.mozilla.org/en-US/docs/Web/API/WebTransport_API
- RTCDataChannel（MDN）：https://developer.mozilla.org/en-US/docs/Web/API/RTCDataChannel
- RTCPeerConnection（MDN）：https://developer.mozilla.org/en-US/docs/Web/API/RTCPeerConnection
- SharedArrayBuffer（MDN）：https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/SharedArrayBuffer
- Clipboard API（MDN）：https://developer.mozilla.org/en-US/docs/Web/API/Clipboard_API
- Keyboard.lock（MDN）：https://developer.mozilla.org/en-US/docs/Web/API/Keyboard/lock
- AudioDecoder（MDN）：https://developer.mozilla.org/en-US/docs/Web/API/AudioDecoder
- DecompressionStream（MDN）：https://developer.mozilla.org/en-US/docs/Web/API/DecompressionStream/DecompressionStream
- DecompressionStream BCD 数据（MDN）：https://github.com/mdn/browser-compat-data/blob/main/api/DecompressionStream.json

**WASM 与性能基准**
- zstd-rs benchmark（第三方，含 bokuweb/zstd-wasm 对比）：https://github.com/shiguredo/zstd-rs
- bokuweb/zstd-wasm（第三方项目）：https://github.com/bokuweb/zstd-wasm
- ffmpeg.wasm Performance（官方）：https://ffmpegwasm.netlify.app/docs/performance/
- ffmpeg.wasm FAQ（官方）：https://ffmpegwasm.netlify.app/docs/faq/
- ffmpeg.wasm Overview（官方）：https://ffmpegwasm.netlify.app/docs/overview/
- voxl benchmark（第三方竞品自测）：https://github.com/shuv1337/voxl
- voxl-server crates.io（第三方）：https://crates.io/crates/voxl-server
- Guacamole 资源账第三方分析（第三方）：https://www.idc10000.net/news/content/9545.html

**lrc 仓库内依据**
- [README.md](../README.md)（实测带宽、crate 布局）
- [spec/PROTOCOL.md](../spec/PROTOCOL.md)（握手、消息、剪贴板、安全边界、relay）
- [spec/CAPABILITIES.md](../spec/CAPABILITIES.md)（能力位、VIEW_ONLY、窗口模式）
- [spec/REALTIME-MEDIA.md](../spec/REALTIME-MEDIA.md)（v2 媒体、TCP 兜底、明文边界）
- [docs/SPEC-PERSONAL-REMOTE.md](../docs/SPEC-PERSONAL-REMOTE.md)（账号、目录、Grant、会话占用）
- [docs/PERSONAL-DIRECTORY-DEPLOY.md](../docs/PERSONAL-DIRECTORY-DEPLOY.md)（TLS/nginx 证书与目录部署）
- [docs/VPS-DEPLOY.md](../docs/VPS-DEPLOY.md)（VPS UDP 安全组与 relay 部署记录）
- [crates/lrc-codec/src/lib.rs](../crates/lrc-codec/src/lib.rs)（块格式与四种无损 mode）
- [crates/lrc-video/src/ffmpeg.rs](../crates/lrc-video/src/ffmpeg.rs)（Annex B AU、NVENC）
- [crates/lrc-audio/src/lib.rs](../crates/lrc-audio/src/lib.rs)（Windows 回环、Ogg 页）
- [crates/lrc-clipboard/src/lib.rs](../crates/lrc-clipboard/src/lib.rs)（Windows-only，其他平台 stub）
- [crates/lrc-proto/src/input.rs](../crates/lrc-proto/src/input.rs)（输入事件种类）
- [crates/lrc-host/src/cli.rs](../crates/lrc-host/src/cli.rs)（host 参数与默认值）

---

## 6. 实现落地补充（2026-12-17）

> 本节由实现阶段追加，记录最终落地方案与上文“建议架构”的差异，避免文档与代码不一致。

1. **最终实现采用“薄网关 + 浏览器原生 lrc v1 协议”**，而不是 §3.3 中“Rust 网关作为完整控制端、浏览器说私有协议”的形态。
   - `crates/lrc-web` 只做静态资源、`/ws` WebSocket ↔ TCP 透明桥、Origin 校验与并发上限；不解析 lrc 协议，也不保存密码。
   - 浏览器在 WebSocket 内直接完成 `ClientHello(v1)` → HMAC → `ClientCaps` → `VideoFrame` 解码/绘制 → `InputEvent`/`Clipboard`。
   - 选择原因：host 的 v1 块编码器不按 caps 过滤 LOSSLESS，浏览器端已用内嵌 fzstd 实现 4 种无损模式；
     这样避免了网关转码，保留逐块无损与“静止零发送”，网关也无需接触设备密码。代价是浏览器协议/解码复杂度上移、
     暂不支持多观众与账号 Grant；详见 [WEB.md](WEB.md) §2.1。
2. **实测修正**：Linux host v1 虽然 `ClientCaps` 未声明 CLIPBOARD 位，但会话中仍启动剪贴板监听并收发 `Clipboard(0x37)`；
   隔离端到端已验证 xclip ↔ 浏览器文本双向同步。
3. **浏览器 zstd 现状复核**：本机 Chrome 151 仍不支持 `new DecompressionStream("zstd")`（实测抛 Unsupported compression format），
   因此使用纯 JS fzstd 0.1.1（MIT）内嵌解码，而非 WASM；对 64×64 块足够快，且无跨源隔离要求。
4. **Linux host Unicode 注入注意点**：`KeyUnicode` 依赖临时 keycode 映射，host 在 keyup 后立即还原映射；
   浏览器端在 down/up 之间保留 30ms，已实测 Tk Entry 可输入中文。若其他客户端也使用 KeyUnicode，需注意同样时序。
5. **账号模式仍未接入**：当前 Web 入口使用独立密码模式 `lrc-host-web`（127.0.0.1:7810），与 yanfa2 账号面板的
   managed host（7800）并存；目录登录/设备列表/Grant 属于后续阶段（[WEB.md](WEB.md) §6）。
6. **验证**：`cargo test -p lrc-web`（10 项）与隔离 Xvfb + Chrome CDP 端到端（登录/错误密码/画面/鼠标/键盘/Shift/中文/剪贴板/自动重连）
   均通过；部署态 1920×1080 只读验证 0 解码错误。截图见 `docs/images/web-login.png`、`docs/images/web-desktop-test.png`。
