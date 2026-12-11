# 远程桌面技术前沿调研（2026-12）

> **目标**：以用户体验排序——**流畅度第一、低延迟第二、清晰度/分辨率第三**——调研当前主流与前沿的远程桌面技术、协议和产品，并给出 lrc 可执行的演进路线。
>
> **方法**：以官方文档、标准/RFC、第三方实测为优先；厂商宣传单独标注。检索与访问日期：2026-12-10。本文不修改代码；lrc 现场数据引用自 [FRAMERATE-REVIEW.md](</D:/lrc/docs/FRAMERATE-REVIEW.md>)。
>
> **证据分级**：`官方` = 厂商/标准组织文档；`第三方` = 独立实测或论文；`厂商口径` = 官方宣传页，未经独立验证；`未找到` = 检索范围内无可靠公开数据。

---

## 0. 一页结论

1. **行业已经把"帧率"当成第一体验变量，而不是码率或分辨率。** 第三方 NVIDIA LDAT 实测：Citrix HDX 从默认 30fps 提到 60fps，端到端输入延迟从 106ms 降到 58ms（−45%）；VMware Blast 从 30fps 提到 60fps，平均延迟低 53ms（−45%）[[1]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-citrix-hdx/)[[2]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-vmware-blast/)。这说明"30fps 默认值"本身就是最大的体验 bug。
2. **最成熟的体验架构是"运动时视频、静止时无损"**：Citrix Build-to-Lossless 在屏幕活动时用 H.264/H.265/AV1，活动停止后逐步锐化到像素级无损，并明确"有损质量随资源自适应，以维持尽可能高的帧率"[[3]](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2507-ltsr/graphics/thinwire/thinwire-selective-encoder/build-to-lossless)；RDP 的 mixed-mode 把约 80% 的文本与图像/视频分开编码[[4]](https://learn.microsoft.com/en-us/azure/virtual-desktop/graphics-encoding)。这正好对应"流畅度优先、清晰度在静止时补齐"。
3. **lrc 的块模式适合做"静止/文字/无损层"，不适合做"运动层"。** lrc 的 64×64 块 JPEG/zstd + 零变化零发送在办公/文字场景很强，但 Windows 上全屏变化时 510 块串行编码约 174ms/帧（5.7fps；Linux 已并行），且移动画面没有帧间预测；行业在运动内容上已经统一走硬件 H.264/HEVC/AV1 整帧编码。
4. **lrc 的视频模式方向正确，但当前管线远未发挥硬件能力。** 现场 `--fps 60 --video-max-fps 60` 下 video 模式只有 18.2fps；而 NVIDIA NVENC 在 1080p、P1、CBR、低延迟档的公开吞吐是 HEVC **1134fps**、AV1 **1076fps**（Blackwell）[[5]](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/nvenc-application-note/)。**18fps 不是编码器上限**，瓶颈在采集/送帧/ffmpeg 同步/发送/ack 链路上，应该先做 per-stage 计时，而不是继续调编码参数。
5. **传输层的正确方向是 UDP + 低延迟拥塞控制 + FEC/选择性重传 + 帧级 deadline。** RDP Shortpath 用 UDP/STUN/TURN 并保留 TCP 回退[[6]](https://learn.microsoft.com/en-us/azure/virtual-desktop/configure-rdp-shortpath)；Sunshine 默认 20% FEC[[7]](https://docs.lizardbyte.dev/projects/sunshine/master/md_docs_2configuration.html)；SCReAMv2 明确把"remote control"列为目标场景[[8]](https://datatracker.ietf.org/doc/draft-ietf-ccwg-rfc8298bis-screamv2/)。lrc 的 1 秒一次 `FrameAck` 和 8MB 应用层窗口需要先改。
6. **编码选型：H.264 保底、HEVC 主力、AV1 逐步引入；文本清晰度用 4:4:4 / ROI / 静止无损，不要押注硬件 SCC。** HEVC 同质量比 H.264 省 25–50% 码率（微软官方口径）[[4]](https://learn.microsoft.com/en-us/azure/virtual-desktop/graphics-encoding)；NVENC 支持 HEVC 4:4:4[[5]](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/nvenc-application-note/)[[10]](https://developer.nvidia.com/video-encode-decode-support-matrix)；但 AV1 硬编只到 4:2:0，HEVC SCC 目前主要是 Intel Arc 暴露[[9]](https://www.intel.com/content/www/us/en/support/articles/000098345/graphics.html)，客户端硬解覆盖有限。
7. **采集/呈现的下一跳是零拷贝 + 最新帧 + flip 呈现。** Windows 侧 DXGI Desktop Duplication 做主路径、WGC 做窗口/HDR/回退[[11]](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture)；呈现侧 flip model + waitable swapchain + `SetMaximumFrameLatency(1)` + DirectFlip 可减少 1–2 帧排队与 DWM 合成开销[[12]](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/for-best-performance--use-dxgi-flip-model)。Linux/Wayland 则应上 PipeWire DMA-BUF。
8. **路线建议：H0 先修"帧率/ack/统计"（1–2 周），H1 做"零拷贝硬编 + Build-to-Lossless 双模 + 客户端 flip/硬解"（1–3 个月），H2 再上 AV1/120Hz/WebTransport/Linux PipeWire（3–9 个月）。** 不建议现在全量重写 WebRTC，也不建议为 AV1 SCC/8K 牺牲当前帧率。

---

## 1. 先定义"好体验"：三个维度与权重

### 1.1 指标

| 维度 | 一级指标 | 二级指标 | 目标（lrc 建议） |
|---|---|---|---|
| 流畅度 | 帧率稳定性、卡顿率 | 帧间隔 p99、jank 比例（>1.5×刷新周期）、freeze 次数、模式切换停顿 | 1080p 60fps 常态；p99 帧间隔 ≤ 1.5×16.7ms；切换/首帧 ≤100ms |
| 低延迟 | click-to-photon / input-to-photon | p50/p95/p99；采集/编码/网络/解码/呈现各段耗时 | LAN p95 ≤50ms；WAN p95 ≤100ms（物理 RTT 另计） |
| 清晰度 | 文字可读性、色彩、分辨率 | 4:4:4/4:2:0、静止无损、文本 ROI、SSIM/PSNR | 运动时 1080p/60fps；静止时像素级无损或 4:4:4 |

本文把权重按 **流畅度 50% / 延迟 30% / 清晰度 20%** 处理；这是建议值，不是行业标准。理由是：画面不流畅（掉帧、卡顿、忽快忽慢）对操作信心的破坏，通常大于几十毫秒的稳定延迟，也大于短期分辨率下降。

### 1.2 为什么"帧率第一"不是口号

- **帧率直接决定等待时间。** 30fps 下，一次屏幕更新最多等 33.3ms；60fps 下最多等 16.7ms。GO-EUC 用 NVIDIA LDAT 实测，Citrix HDX 30→60fps 使端到端延迟从 106ms 降到 58ms（−45%），VMware Blast 60fps 比 30fps 平均低 53ms（−45%）[[1]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-citrix-hdx/)[[2]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-vmware-blast/)。测试**没有使用 GPU 加速**，且两者默认都是 30fps——默认值本身就是瓶颈。
- **刷新率同样影响 click-to-photon。** 同一套 LDAT 基线：60Hz 平均 52.19ms、120Hz 24.39ms、144Hz 20.98ms[[13]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-introduction-and-baselines-of-the-nvidia-ldat-research/)。所以"客户端呈现/显示链路"和协议同样重要。
- **低帧率会被用户直接感知为"不跟手"。** 云游戏/云桌面 QoE 研究指出，接近 60fps 才能让画面切换顺畅、输入与画面同步；低于 30fps 会出现明显的不响应感[[14]](https://www.sciencedirect.com/science/article/pii/S1389128626002264)。
- **主观阈值**：L4S 架构 RFC 指出，对要求较高的交互应用，端到端延迟超过 50ms、甚至超过 20ms 就开始显得不自然[[15]](https://www.rfc-editor.org/rfc/rfc9330.html)。这意味着"低延迟"不是追 0ms，而是把排队/卡顿的尖峰压下去。

### 1.3 证据的分级

本文优先采用三类证据：
1. 官方协议/API 文档（Microsoft Learn、Citrix Docs、Omnissa Docs、NVIDIA Docs、IETF）；
2. 第三方独立实测（GO-EUC 的 LDAT 系列、云游戏 QoE 论文）；
3. 厂商宣传（AnyDesk、ToDesk、向日葵、Parsec、PCoIP 等），只用于说明产品定位，不作为技术结论的唯一依据。

---

## 2. 行业全景：主流方案都在做什么

### 2.1 对比表

| 方案 | 定位 | 采集 / 编码 | 传输 | 流畅度关键机制 | 清晰度策略 | 公开数据/证据 |
|---|---|---|---|---|---|---|
| **Microsoft RDP / AVD / W365（Direct Stream）** | 企业 VDI/云桌面 | GPU/CPU 抓屏；mixed-mode（文本 codec + AVC 图像/视频）；整屏 AVC444/HEVC | TCP 起步；Shortpath UDP（STUN/TURN/中继）；TCP 回退 | 路径探测与切换、自适应速率控制、断线重连、整屏视频 profile | 默认 4:2:0；AVC444 4:4:4；约 80% 文本用专用 codec | 官方：UDP 提供更稳定延迟；HEVC 省 25–50% 码率[[4]](https://learn.microsoft.com/en-us/azure/virtual-desktop/graphics-encoding)[[6]](https://learn.microsoft.com/en-us/azure/virtual-desktop/configure-rdp-shortpath) |
| **Citrix HDX / Thinwire** | 企业 VDI/应用 | 服务端抓屏；选择性 H.264/H.265/AV1；H.265 4:4:4[[41]](https://docs.citrix.com/us/en/citrix-virtual-apps-desktops/2607-ltsr/graphics/thinwire/colorspace/colorspace-configuration.html) | EDT（UDP）→ TCP 回退[[39]](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2311/hdx-transport/adaptive-transport.html) | 动态帧率、自适应质量、Build-to-Lossless（活动用视频、静止锐化到无损） | 文本/图像/视频分层；4:4:4；静止像素级无损 | 官方 + GO-EUC：30→60fps 106→58ms[[1]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-citrix-hdx/)[[3]](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2507-ltsr/graphics/thinwire/thinwire-selective-encoder/build-to-lossless) |
| **Omnissa Horizon Blast Extreme** | 企业 VDI | 服务端；H.264/HEVC/AV1/BlastCodec/JPEG/PNG；GPU 编码 | Blast Extreme（UDP，BEAT） | BEAT 按带宽/丢包自适应；多 codec 可选；动态质量 | BlastCodec 轻量；HEVC/AV1；JPEG/PNG 无损块 | 官方；GO-EUC：60fps 比 30fps 低 53ms[[2]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-vmware-blast/)[[17]](https://docs.omnissa.com/HorizonOverviewDeployment/BlastExtreme/) |
| **HP Anyware PCoIP Ultra** | 高性能工作站/云桌面 | 主机像素渲染；PCoIP Ultra；CPU AVX2 或 NVENC（GPU Offload） | UDP（PCoIP） | Auto Offload：CPU 保真、GPU 提帧率；按活动切换；动态适应 | CPU Offload 偏保真、GPU Offload 偏高动态帧率；厂商强调 bit-exact 无损 | 官方文档索引；厂商称"最高帧率下 bit-exact"；无公开端到端 ms[[18]](https://anyware.hp.com/products/hp-anyware/2025.06/documentation/session-planning-guide/session-planning-for-pcoip-ultra-0) |
| **Parsec** | 低延迟游戏/工作站远控 | DXGI；NVENC/AMF/QSV/H.265；零拷贝 GPU 管线 | 自研 BUD（UDP，P2P，NAT 穿透） | 快速丢包响应、动态码率、P2P、LAN 低延迟 | 未重点宣传 4:4:4；以帧率/延迟优先 | 厂商：LAN 仅增加约 7ms；NAT 穿透 97%；具体实测未公开[[19]](https://support.parsec.app/hc/en-us/articles/32361354307348-Overview) |
| **Moonlight / Sunshine** | 开源自托管游戏串流 | DXGI/NvFBC/WGC/KMS/PipeWire；NVENC/AMF/QSV/VAAPI/VideoToolbox；H.264/HEVC/AV1；4:4:4 | UDP + ENet 控制；RTP 视频；FEC | FEC（默认 20%）、pacing、NVENC P1/低延迟、split encode、最低帧率、DSCP | 支持 YUV 4:4:4、HDR；可用高码率换清晰度 | 官方文档 + 代码[[7]](https://docs.lizardbyte.dev/projects/sunshine/master/md_docs_2configuration.html)[[20]](https://github.com/SunshineStream/Sunshine) |
| **GeForce NOW** | 云游戏（体验标杆） | 云端 GPU；AV1；自研串流 | 自研 UDP/自适应 | Reflex、自适应压缩、目标帧率优先 | 厂商称 AV1、5K120/1080p360（厂商口径） | 厂商[[21]](https://blogs.nvidia.com/blog/geforce-now-thursday-gamescom-2025/)；第三方实测见[[14]](https://www.sciencedirect.com/science/article/pii/S1389128626002264) |
| **AnyDesk** | 消费/商业远控 | 自研 DeskRT codec；P2P/relay | UDP/TCP 自适应 | 低带宽、高帧率、动态质量 | 以帧率/低延迟为主 | 厂商：60fps、平均 <16ms（LAN）[[22]](https://anydesk.com/en/performance) |
| **ToDesk / 向日葵 / TeamViewer** | 消费/商业远控 | 自研/混合 codec（ZeroSync、SADDC 等）；P2P/relay | UDP/TCP | ROI/显著性、FEC、动态帧率、低带宽 | 区域优先/动态清晰度 | 厂商口径：ToDesk 编码 8ms、2K144；向日葵 4K144/8K60、FEC[[23]](https://www.todesk.com/news/711.html)[[24]](https://sunlogin.oray.com/news/60791.html) |
| **RustDesk** | 开源远控 | VP8/VP9/AV1/H.264/H.265 可选；P2P/relay | UDP/TCP | 可配置 codec；硬件编码依赖平台 | 多 codec；实际效果依赖硬件/平台 | 官方文档：codec-preference；除 VP8/VP9 外可能不工作[[25]](https://rustdesk.com/docs/en/self-host/client-configuration/advanced-settings/) |
| **SPICE / NoMachine / Guacamole** | 传统 VDI/浏览器接入 | QXL 命令 + M-JPEG；NX H.264/VP8/JPEG；Guac PNG/JPEG/WebP | TCP/HTTP/WebSocket | 命令树去重、硬件光标、WAN 降色深；Guac 图层缓存 | SPICE 非视频区无损；Guac PNG 无损 | 官方协议文档；无公开统一 ms/fps[[26]](https://www.spice-space.org/spice-for-newbies.html)[[27]](https://guacamole.apache.org/doc/gug/guacamole-protocol.html) |
| **浏览器方案：KasmVNC / Selkies / Neko / Chrome Remote Desktop** | 零安装/Web 接入 | 服务端抓屏；JPEG/WebP/H.264/H.265；WebRTC 或 WebSocket | WebRTC（ICE/STUN/TURN）或 WebSocket | WebRTC 拥塞控制、帧率上限、视频模式；Chrome Remote Desktop 走 WebRTC | WebP/JPEG 有损；局域网可无损 | 官方；Chrome Remote Desktop 用 WebRTC[[28]](https://support.google.com/chrome/a/answer/16364503)；KasmVNC 文档[[29]](https://docs.kasmvnc.com/) |

### 2.2 六条行业共识

1. **UDP 为主、TCP 回退。** RDP Shortpath、Citrix EDT、Blast BEAT、Parsec BUD、Moonlight 全部以 UDP 承载媒体；TCP 只做建连/穿透/兜底。原因不是"UDP 更快"，而是避免 TCP 队头阻塞和重传尖峰。
2. **硬件编解码是默认配置。** NVENC/AMF/QSV/VideoToolbox 把编码从 CPU 卸载，P1/低延迟档在 1080p 有 1000fps 级吞吐[[5]](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/nvenc-application-note/)；客户端硬解避免 CPU 软解抖动。
3. **60fps 是"流畅"的基线，30fps 是历史包袱。** 企业 VDI 长期默认 30fps，但第三方实测和产品演进都在往 60fps/120fps 走；默认 30fps 会让"低延迟"优化事倍功半。
4. **内容分层编码。** 文本/UI 用无损块、4:4:4 或专用文本 codec；图像/视频用 H.264/HEVC/AV1。RDP 明确说约 80% 图形数据是文本[[4]](https://learn.microsoft.com/en-us/azure/virtual-desktop/graphics-encoding)；Citrix、PCoIP、Blast 都有类似的"分区/分层"。
5. **清晰度在静止时补齐。** Build-to-Lossless 是最有代表性的设计：运动时允许有损以保帧率，静止后锐化到像素级无损[[3]](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2507-ltsr/graphics/thinwire/thinwire-selective-encoder/build-to-lossless)。这比"全程 4:4:4 无损"更能同时满足流畅和清晰。
6. **弱网恢复靠 FEC + 选择性重传 + 帧级 deadline，而不是"死等重传"。** Sunshine 默认 20% FEC[[7]](https://docs.lizardbyte.dev/projects/sunshine/master/md_docs_2configuration.html)；SRT 的 Too-Late Packet Drop 思路是过期包直接丢；WebRTC 用 NACK/PLI/FIR + FEC。对已经超过显示 deadline 的帧，重传只会增加延迟。

### 2.3 三条路线差异

- **企业 VDI（RDP/Citrix/Blast/PCoIP）**：优先文本质量、安全、集中管理、带宽可控；很多部署仍默认 30fps/4:2:0，但正在补 UDP、HEVC/AV1、4:4:4、60fps。
- **游戏/低延迟（Parsec/Moonlight/GFN）**：优先帧率、延迟、硬件编码；FEC、pacing、NVENC P1、120fps、HDR 是标配；文本清晰度不是第一目标。
- **消费远控（AnyDesk/ToDesk/向日葵/RustDesk）**：优先穿透率、易用性、低带宽；自研/混合 codec、P2P/relay；技术透明度低，厂商口径多。

---

## 3. 关键技术拆解

### 3.1 内容分层与 Build-to-Lossless

**问题**：远程桌面同时包含文本、图像、视频。用同一种有损 codec 处理全部内容，要么文字糊，要么视频码率爆炸；用纯无损块处理全部内容，运动时帧率崩。

**行业做法**：
- **RDP mixed-mode**：先检测视频；文本/图像/视频分别编码；文本用专用 codec，图像用 AVC/RemoteFX，视频用 AVC/H.264；整屏视频可切到 AVC444/HEVC 全屏 profile[[4]](https://learn.microsoft.com/en-us/azure/virtual-desktop/graphics-encoding)。
- **Citrix Thinwire**：分区/选择性编码 + 视频 codec；Build-to-Lossless 在活动时用 AV1/H.265/H.264，停止后逐步锐化到无损；官方称其通常比"视觉无损 H.264 4:4:4"帧率更高，因为资源占用更低[[3]](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2507-ltsr/graphics/thinwire/thinwire-selective-encoder/build-to-lossless)。
- **PCoIP Ultra**：Auto Offload 在 CPU（保真）和 GPU（高动态帧率）之间自动切换[[18]](https://anyware.hp.com/products/hp-anyware/2025.06/documentation/session-planning-guide/session-planning-for-pcoip-ultra-0)。
- **Blast Extreme**：H.264/HEVC/AV1/BlastCodec 多 codec，按客户端能力与网络选择[[17]](https://docs.omnissa.com/HorizonOverviewDeployment/BlastExtreme/)。

**对 lrc 的启示**：lrc 已有两块拼图——块级无损（文字）和整帧视频（运动），缺的是"统一调度 + 静止补齐"：
```
运动 → 硬件 H.264/HEVC/AV1 整帧（保帧率、控码率）
静止 → 块级无损/4:4:4 逐块补齐（保文字、像素级清晰）
切换 → 渐进/无感，避免 300ms 级停顿
```
这比"全程块模式"或"全程视频"都更符合"流畅度 > 延迟 > 清晰度"。

### 3.2 编码器选择：H.264 保底，HEVC 主力，AV1 渐进

| 编码 | 优势 | 局限 | 建议 |
|---|---|---|---|
| **H.264/AVC** | 全平台硬编/硬解；低延迟参数成熟；4:4:4 存在但仅 CAVLC | 同质量码率高于 HEVC/AV1 | 兼容保底；老客户端/浏览器首选 |
| **HEVC/H.265** | 同质量比 H.264 省 25–50% 码率；NVENC 支持 4:4:4、10-bit、8K；低延迟档吞吐高 | 客户端硬解覆盖不如 H.264；微软 AVD 的 HEVC 硬编在 4:4:4 时会回退 4:2:0 | **默认主力**（两端支持时）；文本模式可尝试 4:4:4 |
| **AV1** | 压缩效率更高；Ada/RDNA3/Arc 硬编；适合高分辨率/低码率 | NVENC AV1 仅 4:2:0，不暴露 SCC；客户端硬解覆盖仍不如 HEVC；编码生态较新 | 在"两端都硬解 AV1"时逐步引入；不要作为唯一路径 |
| **HEVC SCC** | 屏幕内容工具（IBC/palette/ACT）对文本/图形最友好 | 公开硬编主要 Intel Arc/Core Ultra；NVENC 无 SCC；客户端解码受限 | 不作为近期主线；可作为 Intel 宿主的可选清晰度档 |
| **AV1 SCC** | 规范内含屏幕内容工具 | 主流硬编未暴露 SCC；软编太慢 | 观察，不押注 |

**关键数据**：NVENC P1 + CBR + 低延迟，1080p YUV 4:2:0 的公开吞吐：HEVC 1134fps（Blackwell）、AV1 1076fps、H.264 977fps[[5]](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/nvenc-application-note/)。**对 60fps 来说，硬件编码器不是瓶颈；瓶颈在送帧、同步、采集、发送和调度。** lrc 现场 video 模式只有 18.2fps，进一步印证了这一点。

**文本清晰度的正确做法**（按优先级）：
1. 静止时块级无损/逐块补齐（成本最低，效果最好）；
2. 文本 ROI 低 QP / 独立无损块（避免全屏 4:4:4 的码率代价）；
3. HEVC 4:4:4（NVENC 支持，但客户端要能解；微软 AVD 的 HEVC 硬编 4:4:4 会回退 4:2:0，说明生态并不统一）；
4. 客户端锐化/超分（可选，不能替代编码层清晰度，且会增加 GPU/延迟）。

### 3.3 传输：UDP + 拥塞控制 + FEC + 帧级 deadline

**为什么不是 TCP**：TCP 的可靠有序语义会把丢包变成队头阻塞；在 100ms RTT 的链路上，一次丢包可能让画面停几百毫秒。RDP Shortpath 的官方描述是"UDP 提供更好的连接可靠性和更一致的延迟，TCP 作为兼容回退"[[6]](https://learn.microsoft.com/en-us/azure/virtual-desktop/configure-rdp-shortpath)。

**拥塞控制**：
- **GCC（Google Congestion Control）**：WebRTC 的事实标准，基于延迟梯度、丢包和 REMB/transport-cc；draft 明确给出 pacing、过载阈值、降速系数等参数[[30]](https://datatracker.ietf.org/doc/html/draft-ietf-rmcat-gcc-02)。
- **SCReAMv2**：面向实时媒体的自时钟速率控制，明确列出 remote control/AR/VR 用例，支持 L4S，目标是把发送端排队压到最低[[8]](https://datatracker.ietf.org/doc/draft-ietf-ccwg-rfc8298bis-screamv2/)。
- **NADA**：基于丢包/时延/ECN 的 RMCAT 方案[[31]](https://www.rfc-editor.org/rfc/rfc8698.html)。
- **L4S**：网络侧配合的极低排队架构，目标平均排队 <1ms、p99 约 2ms；RFC 明确把 remote desktop 列入受益应用[[15]](https://www.rfc-editor.org/rfc/rfc9330.html)。L4S 需要网络设备支持，不能只改两端，但"低排队"的方向值得借鉴。

**FEC/ARQ**：
- FEC 适合"来不及重传"的场景（I 帧/刷新帧、弱网、高 RTT）；Sunshine 默认 20% FEC，可按丢包调整[[7]](https://docs.lizardbyte.dev/projects/sunshine/master/md_docs_2configuration.html)。
- 选择性重传适合 P 帧的小丢包；但必须带 **帧级 deadline**：超过 playout 预算的包直接丢，避免"补了也来不及"的重传放大。
- ACK 频率要足够高：WebRTC 的 transport-cc 反馈通常是每帧或几十毫秒级；lrc 现在 **1 秒一次** `FrameAck`，完全不足以做延迟梯度控制，也导致 8MB 应用层窗口的"秒级闸门"。

**QUIC/WebTransport**：
- QUIC DATAGRAM 提供不可靠、带拥塞控制的低延迟数据报，适合媒体/游戏；但它没有内置 FEC，拥塞控制默认面向吞吐，不能直接替代自研低延迟栈[[16]](https://www.rfc-editor.org/rfc/rfc9221.html)。
- WebTransport 适合浏览器客户端、连接迁移、0-RTT；对 lrc 这种自研桌面客户端，收益主要是"未来 Web 入口"，不是当前性能瓶颈。
- 结论：**保留 direct_udp/relay_udp，补 CC/FEC/ack；WebRTC/WebTransport 作为浏览器入口的增量能力，不做全量重写。**

### 3.4 采集：DXGI 主路径 + WGC 回退

| 技术 | 适用 | 优点 | 限制 |
|---|---|---|---|
| **DXGI Desktop Duplication** | Windows 全屏 SDR | 脏区/移动区/光标元数据完整；零拷贝纹理；HDR 可 FP16[[37]](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) | 混合 GPU/跨适配器受限；RDP 会话内通常不可用；`ACCESS_LOST` 需重建 |
| **Windows.Graphics.Capture (WGC)** | 窗口捕获、HDR、DDA 回退 | 帧池、HDR、光标开关；Win11 24H2 有 `DirtyRegionMode`/`MinUpdateInterval`[[11]](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture)[[40]](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.dirtyregionmode) | 部分封装/服务场景可能节流；服务不兼容；帧率随合成器 |
| **NVFBC** | 旧 NVIDIA 专用 | 直接到 GPU 内存 | Win10 起已弃用，冻结在旧 SDK；不建议新项目投入[[36]](https://developer.nvidia.com/capture-sdk) |
| **IddCx 虚拟显示** | 无头/固定分辨率宿主 | 可定义 60/120/144Hz、HDR（较新 IddCx） | 本身不是采集 API；后接 DDA/WGC 多一跳 |
| **X11 SHM** | Linux X11 | 简单、兼容；可配 XDamage | 整帧拷贝、每帧 alpha 扫描；1080p60 带宽/CPU 成本高 |
| **PipeWire DMA-BUF** | Linux Wayland | 零拷贝、显式同步、格式随源[[38]](https://docs.pipewire.org/1.2/page_dma_buf.html) | portal 授权、NVIDIA DMA-BUF/modifier 兼容性 |
| **ScreenCaptureKit** | macOS | 官方现代 API、HDR、可配帧间隔/队列深度 | 仅 macOS |

**对 lrc 的建议**：Windows 先保持 DXGI 全屏主路径，新增 WGC 作为**窗口模式/HDR/DDA 失败**的回退；不要把 NVFBC 作为新方向；Linux 的长期方向是 PipeWire DMA-BUF，X11 短期补 XDamage。

### 3.5 呈现与帧调度：比"解码快"更容易被忽视

**行业做法**：
- **flip model + waitable swapchain + `SetMaximumFrameLatency(1)`**：避免传统 blt 模型的额外拷贝和队列；`Present` 与 vblank 对齐，延迟稳定。
- **DirectFlip / Independent Flip**：在窗口/全屏条件满足时绕过 DWM 合成，DWM 可休眠，延迟和功耗更低[[12]](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/for-best-performance--use-dxgi-flip-model)。
- **最新帧覆盖（latest-wins）**：解码/呈现队列只保留最新帧，慢帧直接丢；不要排队累积延迟。
- **硬解直显**：NV12/P010 纹理直接 VideoProcessorBlit 到 swapchain，避免回读 CPU。
- **刷新率匹配**：60/90/120/144Hz 下按 vblank 呈现；高刷屏对 click-to-photon 的改善已被 LDAT 实测（144Hz 20.98ms vs 60Hz 52.19ms）[[13]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-introduction-and-baselines-of-the-nvidia-ldat-research/)。

**lrc 现状**：客户端用 D3D11 `DISCARD` + `Present(1)` + 8ms 定时器；每条 `VideoFrame` 单线程解码，FULL 帧整屏重建。它在 30fps 下够用，但在 60/120fps、全屏视频或高刷屏上会成为瓶颈。建议 H1 改为 flip/waitable + 最新帧队列 + 硬解直显。

### 3.6 QoE 与降级顺序：先降分辨率，最后降帧率

头部云游戏/VDI 的主流做法（第三方实测 + 产品文档）：
- **GeForce NOW / Xbox Cloud Gaming**：带宽不足时优先降分辨率/码率，尽量保持接近 60fps；据 2026 年的第三方测量，Xbox 在丢包恶化时 FHD→HD→SD，帧率仍约 60fps[[14]](https://www.sciencedirect.com/science/article/pii/S1389128626002264)。
- **Citrix Build-to-Lossless**：有损质量自适应资源，以"维持尽可能高的帧率"为目标；清晰度在静止时补回[[3]](https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2507-ltsr/graphics/thinwire/thinwire-selective-encoder/build-to-lossless)。
- **lrc 当前 LADDER 是反的**：30→20→15→10fps 先降帧率，再抬 QP，最后才降分辨率（`crates/lrc-adapt`）。这直接违背"流畅度第一"，应改为：
  1. 先降分辨率/码率（1080p→900p→720p）和 QP；
  2. 帧率守住 60（低带宽至少 30）；
  3. 仅在极低带宽（<1.5Mbps）才退到 20fps；
  4. 任何降级都优先保"帧间隔稳定"，而不是保峰值分辨率。
- **文本例外**：文本可读性对分辨率敏感；不要无脑降分辨率。用文本 ROI/QP 保护、静止无损、客户端锐化来补，而不是牺牲帧率。

---

## 4. 前沿观察（2025–2026）

| 技术 | 成熟度 | 对 lrc 的价值 | 建议 |
|---|---|---|---|
| **AV1 硬编/硬解** | 中高（Ada/RDNA3/Arc 起） | 同画质更低码率；高分辨率/弱网更有利 | 在两端支持时启用；NVENC 只到 4:2:0，别期待 SCC |
| **HEVC 4:4:4** | 中（NVENC 支持；客户端/栈支持不一） | 文本/细线清晰度；比全屏 4:4:4 H.264 更省资源 | 作为"文本增强档"可选；默认仍 4:2:0 + 静止无损 |
| **HEVC SCC** | 低（主要 Intel Arc） | 屏幕内容压缩最好 | 观察；不作为主线 |
| **L4S** | 早期部署（网络需支持） | 极低排队，适合交互 | 跟踪；先实现延迟梯度 CC，不依赖网络改造 |
| **SCReAMv2** | 标准化中（IETF draft，2026） | 面向 remote control 的低延迟 CC | 作为 lrc-udp 的 CC 参考实现 |
| **QUIC DATAGRAM / WebTransport** | 中（QUIC 标准；WebTransport 仍在推进） | 浏览器入口、连接迁移 | 作为 Web 客户端方案，不替代桌面 UDP |
| **WGC DirtyRegionMode / MinUpdateInterval** | 中（Win11 24H2+） | 窗口捕获+脏区，降低 CPU | H1 评估；作为 DDA 回退 |
| **PipeWire DMA-BUF** | 中高（Linux 桌面） | Wayland 零拷贝 | H2 Linux 方向 |
| **120/144Hz 客户端** | 高（硬件普及） | 进一步降 click-to-photon | H1/H2 支持；先保证 60fps 稳定 |
| **AI 超分/降噪** | 中（Maxine VSR 等） | 低分辨率放大、降噪 | 仅非交互/回放；不进交互主链路（GPU/延迟成本） |
| **VVC/H.266** | 早期（硬解/硬编覆盖低） | 下一代压缩 | 观察，不投入 |

**判断**：未来 12 个月对 lrc 真正可落地的前沿是 **AV1 渐进、WGC/PipeWire、L4S 思想、120Hz**；HEVC SCC、VVC、AI 超分都还不是"流畅度第一"的最优解。

---

## 5. lrc 的差距与机会

### 5.1 现状对照

| 维度 | 行业主流 | lrc 现状 | 影响 |
|---|---|---|---|
| **默认帧率** | 60fps 基线；企业 VDI 也在提升 | host `--fps/--video-max-fps` 默认 30；HostCaps 30；client 60 提示被钳回 | 默认体验直接砍半；GO-EUC 证明 30→60fps 延迟 −45% |
| **运动编码** | 硬件 H.264/HEVC/AV1 整帧 + 帧间预测 | 块级 JPEG/zstd（intra-only，Windows 串行；Linux 并行）；video 模式可用但管线受限 | 全屏变化 5.7fps（Windows 串行）；video 现场 18.2fps |
| **静止/文字** | Build-to-Lossless / 4:4:4 / 文本 codec | 块级无损 + 零变化零发送（很强） | 这是 lrc 的优势，应保留并作为"静止层" |
| **传输** | UDP + CC + FEC + 帧 deadline | UDP/relay 有，NACK/RTO 有；无 CC/FEC；1s ack；8MB 应用窗口 | 弱网/高 RTT 下卡顿、全屏块吞吐被 8MB/1s 限制 |
| **采集** | DXGI/WGC；零拷贝 GPU | DXGI；CPU 回读/拷贝；GDI 仅首帧兜底 | 多一次拷贝；RDP/窗口场景缺回退 |
| **编码管线** | 硬件编码器直连 GPU 纹理；异步 | ffmpeg 子进程；1 进 1 出同步等 AU；IDR 重启进程 | 18fps 的可能主因；300ms 级切换停顿 |
| **呈现** | flip/waitable/最新帧/硬解直显 | DISCARD + Present(1) + 8ms 定时器；软解 | 高刷/全屏视频时瓶颈 |
| **统计** | 端到端分段时间戳 | fps 口径混乱；lat_ms 跨机失真；无 encode_ms | 无法归因，容易误判 |

### 5.2 保留什么

- **零变化零发送**：静止时 0 字节，这是 lrc 的差异化优势，也是"静止无损层"的基础。
- **块级无损/混合编码**：文字块用 zstd+左预测，图像块用 JPEG，按块取小；在办公/文字场景非常有效。
- **P2P/relay 路径阶梯**：direct_udp → relay_udp → tcp，符合行业"UDP 优先、TCP 回退"的方向；需要补 CC/FEC，而不是推翻。
- **Rust 单仓、跨平台、自托管**：工程可控，适合做深度优化。

### 5.3 关键洞察：18fps 不是 NVENC 的锅

- 现场：yanfa2（RTX 5090）`--fps 60 --video-max-fps 60`，video 模式 128 个采样中 85 个为 18.2fps；块模式小变化段可到 37–40fps[[33]](</D:/lrc/docs/FRAMERATE-REVIEW.md>)。
- 硬件：NVENC P1 1080p HEVC 1134fps、AV1 1076fps（Blackwell）[[5]](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/nvenc-application-note/)。
- Linux host 的 `grab_done + interval` 节拍上限约 44fps，也高于 18fps；说明还有额外等待/阻塞。
- 结论：**18fps 的瓶颈在采集/送帧/ffmpeg 同步/发送/ack/模式切换，而不是编码器算力。** 应先加 per-stage 计时（capture/hash/submit/encode/send/ack），再决定改 ffmpeg 还是换进程内 NVENC。

### 5.4 目标架构（建议）

```
采集（DXGI/WGC，GPU 纹理，脏区/光标）
   │  零拷贝
   ▼
内容分层：文本/图像/视频
   │
   ├─ 运动：NVENC/AMF/QSV HEVC/AV1 整帧，P1/ull/CBR，异步双缓冲
   └─ 静止：块级无损/4:4:4 逐块补齐（Build-to-Lossless）
   │
   ▼
发送：UDP + 延迟梯度 CC + FEC/选择性重传 + 帧 deadline + pacing
   │
   ▼
接收：抖动缓冲（0–2 帧自适应）+ 最新帧覆盖
   │
   ▼
解码：硬解（D3D11VA/VAAPI/VideoToolbox）→ 直显
   │
   ▼
呈现：flip/waitable + DirectFlip + 60/120Hz vblank
```

---

## 6. 路线图

### H0：先修"帧率/ack/统计"（1–2 周，低风险）

1. 默认/面板显式 60fps；HostCaps 与实际发送一致；客户端 `FrameRate` 提示真正生效。
2. `FrameAck` 从 1s 改 50–100ms（统计行仍 1s）；host 流控改用 UDP 在途窗口；丢帧不再全量重扫。
3. Windows 移植 Linux 的并行块编码；Linux 节拍改 `t_cap + interval`。
4. 视频链路加 per-stage 计时；临时开 `LRC_VIDEO_DEBUG=1` 定位 18fps；IDR 不重启 ffmpeg。
5. ABR 阶梯反转为"先降分辨率/QP、守帧率"。
6. 修 stats：`fps` 分逻辑帧/消息、`lat_ms` 仅在时钟可比时展示、补 `encode_ms/decode_ms/present_ms`。

**预期**：默认 60fps；全屏块从 5.7fps 提升到 25fps+；1s ack 导致的秒级停顿消失；video 18fps 定位后再优化。

### H1：架构升级（1–3 个月，中风险）

1. **采集**：DXGI 主路径 + WGC 回退（窗口/HDR/ACCESS_LOST）；GPU 纹理直接进编码器，去掉 CPU 回读。
2. **编码**：进程内 NVENC/AMF/QSV（或改造 ffmpeg 管线为异步、零拷贝、持久进程）；HEVC 默认、H.264 回退、AV1 可选；P1/ull/CBR/无 B 帧/长 GOP/intra-refresh。
3. **双模**：运动视频 + 静止块级无损/4:4:4 渐进补齐；模式切换无 300ms 停顿。
4. **传输**：延迟梯度 CC（GCC/SCReAM 简化版）+ FEC（5–20%，按丢包/帧重要性）+ 帧级 deadline + pacing；ack 50ms 级。
5. **客户端**：硬解 + 最新帧队列 + flip/waitable + DirectFlip；60/120Hz；文本锐化可选。
6. **体验**：光标本地合成、输入预测/本地回显、首帧优化、断线快速恢复。

**验收**：1080p60 LAN p95 E2E ≤50ms；WAN 60fps/8–15Mbps、p99 帧间隔 ≤2×；文字静止像素级无损；窗口模式不再强制块模式。

### H2：前沿能力（3–9 个月，战略性）

1. AV1 在两端硬解可用时启用；HEVC 4:4:4 作为文本增强档。
2. 120/144Hz 客户端支持；高刷屏 + VRR 呈现。
3. Linux/Wayland PipeWire DMA-BUF；X11 补 XDamage。
4. WebTransport/WebRTC 浏览器入口（不是替换桌面 UDP）。
5. HDR、10-bit、多显示器、剪贴板/文件/音频同步。
6. 跟踪 L4S/SCReAMv2、WGC DirtyRegionMode、Intel HEVC SCC。

### 不建议做

- **全量重写 WebRTC**：对自托管桌面客户端，收益不如"补 CC/FEC + 零拷贝"；WebRTC 的默认 jitter buffer/CC 也需要调，且浏览器生态限制多。
- **押注 AV1 SCC/HEVC SCC 硬件**：主流硬编只到 4:2:0/个别 Intel；文本清晰度用 4:4:4 + 静止无损更现实。
- **8K/超高分辨率优先**：与"流畅度第一"冲突；先保证 1080p60/1440p60。
- **AI 超分进交互主链路**：会增加 GPU 竞争和延迟；只适合回放/非交互。
- **继续用"块 JPEG"承载运动画面**：这是 lrc 当前低帧率的根因之一；块模式应退回"静止/文字层"。

---

## 7. 选型决策表

| 决策点 | 推荐 | 备选 | 不推荐 | 理由 |
|---|---|---|---|---|
| 传输 | 保留 direct_udp/relay_udp，补 CC/FEC/ack | WebRTC（浏览器入口） | 纯 TCP / 全量迁 WebRTC | UDP 降低 HoL；WebRTC 重写成本高、默认缓冲保守 |
| 编码 | HEVC 默认，H.264 回退，AV1 两端支持时启用 | 4:4:4 文本档 | 只押 AV1 / SCC | 硬解覆盖与生态成熟度 |
| 采集 | DXGI 全屏 + WGC 窗口/回退 | IddCx 虚拟屏 | NVFBC | NVFBC 已弃用；WGC 是现代窗口路径 |
| 编码管线 | 进程内硬件编码 + 零拷贝 + 异步 | 持久 ffmpeg 进程 + 零拷贝 | 1 进 1 出同步 ffmpeg + 重启 IDR | 18fps 现场已证明管线是瓶颈 |
| 呈现 | flip/waitable + 最新帧 + 硬解直显 | GDI（兜底） | 排队式呈现 | 降 1–2 帧延迟，避免抖动累积 |
| 清晰度 | 静止无损/4:4:4 + 文本 ROI | HEVC SCC（Intel） | 全屏 4:4:4 换帧率 | Build-to-Lossless 思路 |
| 帧率 | 60fps 基线，120fps 可选 | 30fps 仅极弱网 | 30fps 默认 | 实测 30→60fps 延迟 −45% |
| 降级顺序 | 分辨率/码率 → QP → 帧率（守 30/60） | 内容 ROI 保护 | 先降帧率 | 头部云游戏/VDI 的做法 + lrc LADDER 反例 |

---

## 8. 验收与测量

### 8.1 建议指标

| 场景 | 流畅度 | 延迟 | 清晰度 |
|---|---|---|---|
| LAN 1080p60 | 帧间隔 p99 ≤1.5×16.7ms；jank <1%；无 freeze | click-to-photon p95 ≤50ms | 静止像素级无损；文本 4:4:4/无损 |
| WAN 1080p60 | 帧间隔 p99 ≤2×；模式切换 ≤100ms | p95 ≤100ms（不含物理 RTT 可另计） | 8–15Mbps 下文字可读 |
| 窗口模式 1080p | 支持 video；p99 ≤2× | 与桌面模式同量级 | 视口内文字清晰 |
| 高刷 120Hz | 120fps 呈现或稳定 60fps | p95 进一步下降 | 同左 |

### 8.2 工具

- **PresentMon**：`MsClickToPhotonLatency`、CPU/GPU 帧时长、present 模式[[34]](https://github.com/gametechdev/presentmon)。
- **NVIDIA LDAT / 高速相机**：物理 click-to-photon，GO-EUC 方法论[[13]](https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-introduction-and-baselines-of-the-nvidia-ldat-research/)。
- **协议内时间戳**：采集/编码/发送/接收/解码/呈现 6 个 QPC 点，算 p50/p95/p99；不要用跨机 `GetTickCount64` 直接相减（lrc 的 `lat_ms` 跨机失真就是这个原因）。
- **QoE 标准**：ITU-T G.1072 云游戏意见模型可作为主观/客观指标参考[[35]](https://www.itu.int/rec/T-REC-G.1072)。

### 8.3 A/B 顺序

1. 默认 30 vs 60fps（同内容、同链路）→ 验证 −45% 延迟。
2. ack 1s vs 100ms（固定 510 块/帧）→ 验证 8MB 窗口消失。
3. 块模式 vs video 模式（同 1080p60 内容）→ 验证 video 18fps 的瓶颈段。
4. 软解 vs 硬解、DISCARD vs flip、60Hz vs 120Hz → 验证客户端呈现收益。
5. FEC 0% vs 10% vs 20%（1% 丢包）→ 验证流畅度/码率折中。

---

## 9. 结论

1. **lrc 不需要换赛道，需要换"运动层"和"调度层"。** 块级无损是优势，应保留为静止/文字层；运动层改用硬件 H.264/HEVC/AV1 整帧，配 Build-to-Lossless 式静止补齐。
2. **先修帧率，再谈清晰度。** 60fps 默认、ack 提频、并行编码、Linux 节拍、视频管线计时，是投入产出比最高的 1–2 周工作；清晰度（4:4:4/SCC/8K）应排在后面。
3. **传输保留 UDP/relay，补 CC/FEC/帧 deadline。** 不需要全量 WebRTC；QUIC/WebTransport 只作为浏览器入口。
4. **采集/呈现的零拷贝 + flip + 最新帧，是第二阶段的确定性收益。** 硬件编码器本身不是瓶颈（NVENC 1080p P1 >1000fps），瓶颈在管线。
5. **路线图**：H0（1–2 周）修帧率/ack/统计 → H1（1–3 月）零拷贝硬编 + 双模 + flip/硬解 + CC/FEC → H2（3–9 月）AV1/120Hz/PipeWire/WebTransport。
6. **不要做的事**：全量重写 WebRTC、押注 AV1 SCC 硬件、8K 优先、AI 超分进交互链路、继续用块 JPEG 承载运动画面。

---

## 10. 参考文献

> 访问日期均为 2026-12-10。`厂商口径` 条目已标注。

1. GO-EUC, *Measuring Input Latency in Virtual Desktops: Citrix HDX*, 2023-04-26. https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-citrix-hdx/
2. GO-EUC, *Measuring Input Latency in Virtual Desktops: VMware Blast*, 2023-04-04. https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-vmware-blast/
3. Citrix Docs, *Build to Lossless (Thinwire Selective Encoder)*. https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2507-ltsr/graphics/thinwire/thinwire-selective-encoder/build-to-lossless
4. Microsoft Learn, *Graphics encoding over Direct Stream*, 2025-10-23. https://learn.microsoft.com/en-us/azure/virtual-desktop/graphics-encoding
5. NVIDIA, *NVENC Application Note 13.1*, 2026. https://docs.nvidia.com/video-technologies/video-codec-sdk/13.1/nvenc-application-note/
6. Microsoft Learn, *Configure DS Shortpath for Azure Virtual Desktop*, 2026-11-17. https://learn.microsoft.com/en-us/azure/virtual-desktop/configure-rdp-shortpath
7. Sunshine Docs, *Configuration* (fec_percentage / nvenc_* / minimum_fps_target). https://docs.lizardbyte.dev/projects/sunshine/master/md_docs_2configuration.html
8. IETF, *draft-ietf-ccwg-rfc8298bis-screamv2-03: Self-Clocked Rate Adaptation for Multimedia*, 2026-11-02. https://datatracker.ietf.org/doc/draft-ietf-ccwg-rfc8298bis-screamv2/
9. Intel, *Video Codecs Supported by Intel Arc GPUs*, 2026-04-07. https://www.intel.com/content/www/us/en/support/articles/000098345/graphics.html
10. NVIDIA, *Video Encode and Decode Support Matrix*. https://developer.nvidia.com/video-encode-decode-support-matrix
11. Microsoft Learn, *Screen capture (Windows.Graphics.Capture)*, 2026-12-02. https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture
12. Microsoft Learn, *For best performance, use DXGI flip model*. https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/for-best-performance--use-dxgi-flip-model
13. GO-EUC, *Measuring Input Latency in Virtual Desktops: Introduction and Baselines of the NVIDIA LDAT Research*, 2023-03-17. https://www.go-euc.com/measuring-input-latency-in-virtual-desktops-introduction-and-baselines-of-the-nvidia-ldat-research/
14. Lyu et al., *Systematic assessment of cloud game adaptability for network conditions and user experience*, Computer Networks, 2026. https://www.sciencedirect.com/science/article/pii/S1389128626002264
15. IETF RFC 9330, *Low Latency, Low Loss, and Scalable Throughput (L4S) Internet Service: Architecture*, 2023-01. https://www.rfc-editor.org/rfc/rfc9330.html
16. IETF RFC 9221, *An Unreliable Datagram Extension to QUIC*, 2022-03. https://www.rfc-editor.org/rfc/rfc9221.html
17. Omnissa Docs, *Omnissa Horizon Blast Extreme*, 2026-07-02. https://docs.omnissa.com/HorizonOverviewDeployment/BlastExtreme/
18. HP Anyware, *Session Planning with PCoIP Ultra / Graphics Agent 管理指南*. https://anyware.hp.com/products/hp-anyware/2025.06/documentation/session-planning-guide/session-planning-for-pcoip-ultra-0
19. Parsec, *Overview: BUD protocol / H.265 / zero-copy GPU pipeline*（厂商口径）. https://support.parsec.app/hc/en-us/articles/32361354307348-Overview
20. Sunshine, *README*（硬件编码/采集后端）. https://github.com/SunshineStream/Sunshine
21. NVIDIA Blog, *GeForce NOW Brings RTX 5080 Power to the Ultimate Membership*, 2025-08-21（厂商口径）. https://blogs.nvidia.com/blog/geforce-now-thursday-gamescom-2025/
22. AnyDesk, *Performance*（厂商口径：DeskRT、60fps、<16ms）. https://anydesk.com/en/performance
23. ToDesk, *为什么远控软件都在自研技术*（厂商口径：ZeroSync、编码 8ms、2K144）. https://www.todesk.com/news/711.html
24. 向日葵, *远程桌面控制软件如何提升流畅度*（厂商口径：SADDC/FEC、4K144/8K60）. https://sunlogin.oray.com/news/60791.html
25. RustDesk Docs, *Advanced Settings: codec-preference*. https://rustdesk.com/docs/en/self-host/client-configuration/advanced-settings/
26. SPICE, *Spice for Newbies*. https://www.spice-space.org/spice-for-newbies.html
27. Apache Guacamole, *The Guacamole protocol*. https://guacamole.apache.org/doc/gug/guacamole-protocol.html
28. Google Support, *Chrome Remote Desktop network settings*. https://support.google.com/chrome/a/answer/16364503
29. KasmVNC Docs. https://docs.kasmvnc.com/
30. IETF, *draft-ietf-rmcat-gcc-02: A Google Congestion Control Algorithm for Real-Time Communication*. https://datatracker.ietf.org/doc/html/draft-ietf-rmcat-gcc-02
31. IETF RFC 8698, *NADA: A Unified Congestion Control Scheme for Real-Time Media*. https://www.rfc-editor.org/rfc/rfc8698.html
32. IETF RFC 9000, *QUIC: A UDP-Based Multiplexed and Secure Transport*. https://www.rfc-editor.org/rfc/rfc9000.html
33. lrc, *FRAMERATE-REVIEW.md*（现场审查：yanfa2 60fps 配置下 video 18.2fps、块模式 5.7fps 等）. `D:\lrc\docs\FRAMERATE-REVIEW.md`
34. Intel/GameTechDev, *PresentMon*. https://github.com/gametechdev/presentmon
35. ITU-T G.1072, *Opinion model predicting gaming quality of experience for cloud gaming services*, 2020. https://www.itu.int/rec/T-REC-G.1072
36. NVIDIA, *Capture SDK（NVFBC / Win10 弃用说明）*. https://developer.nvidia.com/capture-sdk
37. Microsoft Learn, *Desktop Duplication API*. https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api
38. PipeWire, *DMA-BUF Sharing*. https://docs.pipewire.org/1.2/page_dma_buf.html
39. Citrix Docs, *Adaptive transport（EDT/UDP）*. https://docs.citrix.com/en-us/citrix-virtual-apps-desktops/2311/hdx-transport/adaptive-transport.html
40. Microsoft Learn, *GraphicsCaptureSession.DirtyRegionMode*. https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.dirtyregionmode
41. Citrix Docs, *Color space configuration（H.265 4:4:4）*. https://docs.citrix.com/us/en/citrix-virtual-apps-desktops/2607-ltsr/graphics/thinwire/colorspace/colorspace-configuration.html

---

## 11. 方法与局限

- **范围**：主流企业 VDI、游戏串流、消费远控、浏览器方案；重点是可落地的采集/编码/传输/呈现，不覆盖安全、身份、文件传输、打印等外围。
- **数据口径**：GO-EUC 的 LDAT 数据是 2022–2023 版本（Citrix CVAD 2212、Horizon 2212、无 GPU 加速、100 次采样），不能直接外推到 2026 版本或 GPU 环境；但"30→60fps 显著降延迟"的方向与多个产品文档一致。
- **厂商口径**：AnyDesk、ToDesk、向日葵、Parsec、PCoIP 的数字来自官方宣传页，未经独立复测；仅用于定位，不用于定量结论。
- **未找到**：ITU-T G.1037（检索无对应建议书；云游戏 QoE 应查 G.1072）；Parsec BUD 的公开实现细节/实测；NVENC 官方毫秒级编码延迟（只有吞吐）。
- **lrc 侧**：本文不重复现场审查的所有细节；18.2fps 的根因仍未定论，需按 §8.3 的 A/B 与 per-stage 计时确认。
- **时效**：Microsoft 在 2026 年把 RDP/AVD 的串流栈品牌化为 Direct Stream (DS)，部分文档仍保留 RDP 术语；阅读时以文档正文为准。

---

*调研：DSH（lead），2026-12-10。仅调研与文档，不涉及 lrc 代码修改。*
