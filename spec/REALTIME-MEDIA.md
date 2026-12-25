# lrc 实时媒体管线规范 v2（目标态）

- **状态**：目标态规范（Target / Draft for implementation）
- **协议版本**：**v2**（`PROTO_VERSION = 2`；当前代码仍为 v1）
- **适用端**：Rust Windows host/client、Rust Linux host/client；PICO/Harmony 按 §11.3 接入
- **关联文档**：[PROTOCOL.md](PROTOCOL.md)（v1 线格式）、[CAPABILITIES.md](CAPABILITIES.md)（v1 能力）、[DEVELOPMENT-GUIDE.md](DEVELOPMENT-GUIDE.md)（变更流程）、[FRAMERATE-REVIEW.md](../docs/FRAMERATE-REVIEW.md)（现场审查）、[REMOTE-DESKTOP-TECH-SURVEY.md](../docs/REMOTE-DESKTOP-TECH-SURVEY.md)（行业调研）

> **本文只描述最终态，不描述过渡折中。** v1 的块模式 `VideoFrame` 与整帧 `VideoAu` 仅作为兼容路径保留；v2 的新会话必须使用本文的媒体管线。v2 是破坏性协议变更，落地前按 [DEVELOPMENT-GUIDE.md §6](DEVELOPMENT-GUIDE.md) 补 RFC、vectors、`lrc-proto` 实现与至少一个客户端互操作。
>
> 规范用语：**必须/MUST**、**应当/SHOULD**、**可以/MAY**。本文的字节偏移均为消息层**小端**；v1 可靠 UDP 内层字段仍为大端。

---

## 0. 摘要

v2 把 lrc 从"块差分 + 可选整帧视频"的单一路径，改为**控制与媒体分离、运动与静止分层**的实时媒体管线：

```
采集（GPU 纹理，DXGI/WGC/X11/PipeWire）
  → 内容分类（motion/text/video）
  → 双模：
       运动：进程内硬件编码 H.264/HEVC/AV1 整帧（低延迟、帧间预测）
       静止：块级无损/4:4:4 补丁（零变化零发送、像素级清晰）
  → 不可靠媒体数据报（最新帧覆盖、FEC、帧级 deadline、pacing）
  → 延迟梯度拥塞控制（帧率优先，先降分辨率/QP，最后降帧率）
  → 客户端硬解 + 最新帧队列 + flip/waitable 呈现
```

**体验排序**：流畅度 > 低延迟 > 清晰度。任何实现取舍必须按此顺序裁决；清晰度通过"运动时有损、静止时无损"补齐，而不是牺牲帧率。

---

## 1. 目标与非目标

### 1.1 目标（按优先级）

| 优先级 | 目标 | 量化口径 |
|---|---|---|
| P0 流畅度 | 1080p 60fps 稳定；帧间隔可预测；无累积排队 | 帧间隔 p99 ≤ 1.5×16.7ms；jank（>1.5×刷新周期）<1%；freeze（>200ms 无新帧）0 次/10min |
| P0 流畅度 | 模式切换无黑屏、无长停顿 | 切换动作 ≤100ms（不含 1s 防抖）；切换期间保持上一帧 + 补丁 |
| P1 低延迟 | LAN click-to-photon p95 ≤50ms；WAN p95 ≤100ms（30ms RTT 场景；更远按 RTT 预算增加） | 采集/编码/网络/解码/呈现分段可测；会话时钟校准 |
| P1 低延迟 | 输入事件不排在视频帧后面 | 控制通道与媒体通道分离；输入 P95 端到端 ≤ 网络 RTT + 1 帧 |
| P2 清晰度 | 静止时像素级无损；文字清晰 | 静止后 250ms 内开始补齐、500ms 内追平；切换动作 ≤100ms；4:4:4 作为可选文本档 |
| P2 清晰度 | 运动时保持可读 | 1080p 60fps 下文本区域 QP/ROI 保护；不因清晰度降帧率 |

### 1.2 非目标

- 不做多用户/多租户/SFU/Simulcast。
- 不做 8K 优先；4K/120Hz 是可选能力，不是基线。
- 不做浏览器 WebRTC 全量替代；浏览器入口是后续增量（见调研报告）。
- 不做 AV1 SCC/HEVC SCC 硬件押注；文本清晰度用补丁层 + 4:4:4 解决。
- 不把 TCP 当作体验路径；TCP 仅作受限网络兜底，允许降级到 30fps。

---

## 2. 设计原则

1. **控制与媒体分离。** 输入、握手、窗口、剪贴板走可靠有序控制通道；视频/补丁走不可靠媒体通道。媒体丢包不能阻塞输入。
2. **媒体不可靠、应用层可恢复。** 媒体包不重传（关键帧可选择性 NACK）；用 FEC、最新帧覆盖、帧级 deadline 和关键帧请求恢复，避免 TCP 式队头阻塞。
3. **运动用帧间编码，静止用无损补丁。** 块编码不再承载运动画面；它只作为"静止/文字层"的补丁编码。
4. **最新帧覆盖（latest-wins）。** 解码/呈现队列最多保留 1 个待处理帧；慢帧直接丢，绝不排队累积延迟。
5. **帧率优先的自适应。** 带宽不足时先降分辨率/码率/QP，最后才降帧率；帧率下限 30fps（极弱网可进补丁模式）。
6. **零拷贝。** 采集纹理直接进硬件编码器；解码纹理直接进 swapchain；热路径不做 CPU 回读（分类器允许少量采样回读）。
7. **可观测。** 每段有计时点；端到端用会话时钟；stats 不阻塞热路径。
8. **无感切换。** 任何模式/分辨率/编码器切换都保留最后一帧，先补丁后视频，不要求客户端清屏重建。

---

## 3. 总体架构

### 3.1 组件

| 组件 | 职责 | 主要 crate |
|---|---|---|
| Capture | 抓 GPU 纹理、脏区、光标、时间戳；DXGI/WGC（Win）、X11/PipeWire（Linux） | `lrc-capture`、`lrc-linux` |
| Classifier | 按 tile 统计 motion/text/video；决定 VIDEO/PATCH/REFINE | `lrc-host`（新 `media/classify`） |
| VideoEncoder | 进程内硬件编码 H.264/HEVC/AV1；零拷贝；可请求 IDR | `lrc-video`（重写接口） |
| PatchEncoder | 块级无损/JPEG 补丁；复用 `lrc-codec` | `lrc-host`、`lrc-codec` |
| MediaSender | 分片、FEC、pacing、CC、关键帧策略 | `lrc-udp`（新 media 通道）、`lrc-host` |
| Control | 握手、Caps、输入、窗口、剪贴板、ClockSync | `lrc-proto`、`lrc-transport` |
| MediaReceiver | 重组、FEC 恢复、latest-wins、deadline | `lrc-client`（新 `media`）、`lrc-udp` |
| Decoder | 硬件解码（D3D11VA/VAAPI/VideoToolbox），CPU 回退 | `lrc-video`、`lrc-client` |
| Presenter | flip/waitable、DirectFlip、补丁合成、光标、vblank | `lrc-render`、`lrc-client` |
| Metrics | 分段计时、会话时钟、stats 行 | `lrc-host/stats.rs`、`lrc-client/state.rs` |

### 3.2 线程模型

**Host**

```
[Capture thread] --(mailbox size=1)--> [Encoder thread] --(queue size=2)--> [Pacer/Sender thread]
        |                                      |                                     |
        +--> [Classifier/Patch] ---------------+--> [MediaSender control] <----------+
                                                          |
[Reader thread] <-- control channel -- [Feedback/CC thread] --+
[Input/Control] -- reliable control channel
```

- Capture 线程按显示刷新率取帧；编码器忙时覆盖旧帧（除 keyframe）。
- Encoder 线程独占编码器；不做同步等待，不重启进程。
- Pacer 线程按 CC 目标码率发送；媒体队列满时丢最旧 P 帧，不丢 keyframe。
- Reader 线程只读控制消息；Feedback 线程处理媒体反馈并更新 CC。
- 所有跨线程共享只用原子计数/有界通道；禁止长持锁。
- v2 的 UDP **demux 必须在 `UdpConn` 之前**：每个 socket 先按首字节分流（0x01..0x7F → 可靠控制，0x80.. → v2 媒体/反馈），再交给各自的队列/线程。
- CC → Encoder 用有界命令邮箱（`Keyframe/SetBitrate/SetQuality/SetResolution`），不直接跨线程调用编码器；状态机由 host pipeline 线程驱动。

**Client**

```
[Recv thread] -> [Reassembly/FEC] -> [latest-frame queue size=1] -> [Decode thread]
                                                                        |
                                                                  [queue size=1]
                                                                        v
[Input/Control] <-- control -- [Render thread: flip/waitable, patches, cursor, present]
```

- 重组/FEC 在收包线程或独立线程；只保留最新完整帧。
- 解码线程输出 GPU 纹理；呈现线程按 vblank 呈现；不等待网络。
- 输入立即走控制通道；光标本地合成/预测；不随视频帧排队。
- Client 的 `decode_ms/present_ms/display_hz` 由反馈聚合器（每 50ms）汇总后发送；不得在呈现热路径直接锁/发网络包。

### 3.3 帧空间

- 所有媒体帧共享一个 `frame_space`：初始由 `ServerHello` 定义；客户端发 `SelectDisplay`/`SelectWindow` 后，host 用 `DisplayList`/`CaptureRect(0x35)` 更新。
- 视频帧与补丁帧使用同一坐标系；补丁的 tile 坐标以帧空间左上角为原点。
- `frame_id` 是**会话内单调递增的 u32**，视频帧和补丁帧共用一个序列；`0` 保留，首个视频帧从 `1` 开始，回绕时跳过 0；比较用模 2³² 的半区间规则。
- `base_frame_id` 仅补丁使用：必须是**非 0**，且等于客户端当前基底（最近一个**完整视频帧**，普通 keyframe 或 `ANCHOR`）的 `frame_id`；`0` 只用于视频帧。补丁不推进基底。
- `frame_space` 是**原生采集/输入/补丁坐标**，只由 `ServerHello` 和 host 发出的 `CaptureRect(0x35)`/`DisplayList` 改变；CC 降分辨率只改变 `encode_size`，不得发 `CaptureRect`、不得改变输入/补丁坐标。
- `encode_size` 由每个视频 AU 的 SPS 携带；客户端解码后按 SPS 尺寸缩放/letterbox 到 `frame_space`，再叠补丁。补丁始终在 `frame_space` 坐标，不与缩放后的视频同一分辨率。
- 切显示器/窗口会改变帧空间：host 发 `CaptureRect(0x35)`（切屏时先发 `DisplayList`），随后发关键帧；客户端重建纹理但保留最后一帧直到新帧到达。

---

## 4. 内容模型与状态机

### 4.1 内容分类

以 64×64 tile 为基本单位（与现有块网格一致）。分类器只对脏区 tile 计算，避免全屏扫描。

| 指标 | 计算 | 用途 |
|---|---|---|
| `motion_ratio` | 本帧变化 tile 数 / 总 tile 数 | VIDEO/PATCH 切换 |
| `text_ratio` | 高对比边缘采样 / 采样数（每 4 像素采样） | 文本 ROI/补丁优先级 |
| `color_count` | 每 tile 颜色数（采样） | 判断图像/视频 vs 文本 |
| `dirty_ratio` | dirty rect 覆盖面积 / 帧面积 | 采集/补丁节流 |

**判定（必须可调，默认值）**：

- `motion_ratio ≥ 0.45` 连续 3 帧 → 进入 VIDEO（若已在 VIDEO 则保持）。
- `motion_ratio ≤ 0.10` 连续 **250ms**（按 fps 换算帧数：60fps≈15 帧，30fps≈8 帧，120Hz≈30 帧）→ 进入 REFINE（停止视频，开始补丁补齐）。
- 模式最短停留 1000ms，避免抖动；enter/exit 阈值不得相同（滞回）。
- `text_ratio` 高的 tile 在补丁层优先全质量；视频层若编码器支持 ROI，则对这些区域降 QP。

### 4.2 Host 状态机

| 状态 | 行为 | 进入条件 | 退出 |
|---|---|---|---|
| `INIT` | 建编码器、校色/尺寸、等 MediaCaps/ContentHint | 会话建立 | 首个普通 keyframe 就绪 → `VIDEO`；编码器不可用 → 关闭并按 v1 重连 |
| `VIDEO` | 全帧硬件编码；补丁层暂停 | motion 高 | motion 低连续 250ms → `REFINE` |
| `REFINE` | 停止视频；对脏 tile 发无损补丁；`base_frame_id` = 最后一个完整视频帧 | `VIDEO` 退出 | 补丁追平（无脏 tile）→ `PATCH`；motion 高连续 3 帧且 dwell≥1s → `VIDEO_PENDING` |
| `PATCH` | 只发补丁 + 必要 `ANCHOR` keyframe；零变化零发送；`dirty_pending` 非空时按 §6.4 条件发锚点 | `REFINE` 完成 | motion 高连续 3 帧 → `VIDEO_PENDING`；锚点 keyframe 发出后仍留在 `PATCH` |
| `VIDEO_PENDING` | 继续发补丁；请求 IDR；等待编码器 keyframe | 从 `PATCH` 进入 | keyframe AU 就绪 → `VIDEO`（客户端收到后替换基底） |
| `RECOVER` | 保持最后一帧；请求 IDR；降低发送队列 | 关键帧丢失/解码失败/反馈 `keyframe_missing` | keyframe 发出并确认 → `VIDEO`；超时 → `DEGRADED` |
| `DEGRADED` | 降分辨率/QP；仍保 30fps；极弱网转补丁模式 | CC 低于当前档位下限 | 码率恢复 → 回 `VIDEO`/`PATCH` |
| `STOPPED` | 关闭编码器/线程 | 会话结束 | — |

**必须遵守**：
- `PATCH → VIDEO_PENDING` 期间不得清空补丁；客户端继续显示旧基底 + 补丁。
- `VIDEO_PENDING → VIDEO` 只在完整 keyframe AU 编码完成后发生；客户端收到 keyframe 后才替换基底。
- `RECOVER` 不得要求客户端整屏重建；客户端保留最后一帧。
- 模式切换不得重启编码器进程；IDR 必须通过编码器 API 请求。

### 4.3 Client 状态机

| 状态 | 行为 | 退出 |
|---|---|---|
| `WAIT_KEYFRAME` | 显示最后一帧/占位；发 KeyframeRequest；1s 超时重发 reason=loss + MediaControl 降档 | 收到 `ANCHOR` keyframe → `PATCH`；收到普通 keyframe → `VIDEO` |
| `VIDEO` | 解码/呈现视频帧；补丁叠加 | 连续 500ms 未收到视频帧且收到补丁 → `PATCH` |
| `PATCH` | 只应用补丁；`base_frame_id` 必须等于当前基底；`ANCHOR` keyframe 到达后替换基底但仍留在 `PATCH` | 收到非 `ANCHOR` 的完整 keyframe → `VIDEO` |
| `RECOVER` | 丢不完整帧；保留最后完整帧；请求 keyframe | `ANCHOR` keyframe → `PATCH`；普通 keyframe → `VIDEO` |
| `DEGRADED` | 切换解码器分辨率；继续呈现最后帧 | 新配置首帧成功 → `VIDEO`/`PATCH` |
| `STOPPED` | 释放解码器/纹理 | — |

**必须遵守**：
- 客户端任何状态都不得清空最后一帧（除非会话开始）。
- 不完整帧（缺片/FEC 不可恢复）直接丢，不阻塞后续帧。
- 补丁帧：`base_frame_id` 必须非 0 且匹配当前基底视频帧；不匹配或无基底则丢弃并请求 keyframe。
- `RECOVER` 期间继续应用补丁，保持画面可读。

---

## 5. 线格式 v2

> 以下 `MediaCaps/ClockSync/ContentHint/...` 的固定头均指**消息 payload**（不含 1B 消息类型）；线上消息总长 = 1B type + payload。`MediaPacket/FEC/Feedback` 是媒体 datagram，不带 Message type，首字节 `kind` 即其类型。

### 5.1 版本与握手

- `PROTO_VERSION = 2`。**握手分两阶段**：阶段 A（`ClientHello` → `AuthResult`）一律使用 **v1 transport framing**；阶段 B（v2 会话）在收到 `AuthResult(ok)` 后切换为 v2 framing。
- v2 客户端先以 `version=2` 发起；v2 host **必须**同时接受 1 和 2，`ServerHello.version = min(client, host_max)`。v1 host 有两种明确拒绝方式：直接回 `AuthResult(reason=2)`（v1 framing，可能在 `ServerHello` 之前），或 `ServerHello.version=1`。v2 客户端把这两种视为「对端明确不支持 v2」，关闭连接并以 `version=1`、**v1 framing** 重试一次。
- v2 客户端等 `ServerHello` 的窗口为 **1.5s**；窗口内超时、IO/解码失败都是**瞬时错误**：不得据此降级 v1，应在同一路径以 v2 再试一次（每条路径最多一次），再按其它路径/退避重连继续以 v2 协商。
- 一旦收到 `ServerHello.version=2`，HostProof/AuthResult 阶段使用 **5s** 超时；超时或读失败按 v2 断线重连，**不得**误降 v1。
- 降级只在**当前一次连接建立**内生效：连接断开后的下一次重连必须重新以 v2 协商，不继承上一连接（更不跨进程）的降级状态。「兼容模式」标记在 v2 握手成功后立即清除。
- v2 媒体初始化失败（500ms 内缺少任一方 `MediaCaps`、无可用视频/块编码、编码器不可用）必须记录原因并关闭；客户端对该次连接以 `version=1`、v1 framing 重试一次（下一次重连仍重新协商 v2）。不得在同一 v2 连接内混用 v1 媒体。
- 版本 1：完全走 v1 路径，不发送/不接受本文消息；v2 host 对 v1 客户端保持 30fps/8MB/VideoFrame/VideoAu 行为不变。
- 版本 2：双方在 `AuthResult(ok)` 后**同时**切换 v2 framing；随后交换 `ClientCaps(0x08)`/`HostCaps(0x09)` 与 `MediaCaps(0x0A)`。MediaCaps 缺失或无交集按上条「媒体初始化失败」处理；v2 会话内不得回退到 v1 媒体（`VideoFrame`/`VideoAu`）。
- 媒体初始化失败必须记录原因并关闭，UI 标记“兼容模式/降级”；客户端固定只重试 v1 一次，不得无限重试 v2；v2 握手成功建立后必须清除该标记。
- v2 端点在 **v2 会话**的 v1 `ClientCaps`/`HostCaps` 中填真实 `max_fps`（≥60，除非硬件上限更低）与**兼容 codec 子集**（H.264/HEVC/块编码）；AV1/4:4:4 只放 `MediaCaps`，不能要求 v1 `codec_mask` 表达。v1 会话分支仍用 v1 默认 30fps，不得套用 v2 默认。
- **`media_id`**：取 `ServerHello.nonce_s[0..4]` 的小端 u32；若为 0 则用 1。它是 v2 会话的媒体上下文 ID，不是 lrc-udp 的 `conn_id`；host/client 的所有 MediaPacket/FEC/Feedback 都使用该值。
- v2 媒体只在 §5.2 的四个必要位齐全、至少一种视频编码（H.264/HEVC/AV1）和至少一种块编码（LOSSLESS/JPEG/RAW）存在时启动；否则按上条重连 v1。
- 所有新消息必须在 `PROTO_VERSION=2` 下才发送；v1 对端按未知消息忽略。

**v2 启动顺序（必须）**：

```
C→H ClientCaps(0x08)
H→C HostCaps(0x09)
C→H MediaCaps(0x0A)
H→C MediaCaps(0x0A)
C→H ContentHint(0x39)
C→H ClockSync(0x38, request)
H→C ClockSync(0x38, response)
→ 开始媒体（首帧 keyframe）
```

MediaCaps 后 300ms 未收到 ContentHint：host 按 60Hz/60fps/4:2:0/补丁启用处理；客户端可以重发 ContentHint。ClockSync 失败不阻塞媒体，只标记 `e2e=unknown`。

### 5.2 MediaCaps（0x0A，双向）

固定 24 字节（消息层小端）：

| 偏移 | 宽度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 4 | `features_ext` | 扩展能力位（见下） |
| 4 | 2 | `codec_mask_ext` | 扩展 codec 位 |
| 6 | 2 | `max_width` | 最大解码宽；0=按 ServerHello |
| 8 | 2 | `max_height` | 最大解码高；0=按 ServerHello |
| 10 | 1 | `max_refresh_hz` | 60/120/144；0=按 60 |
| 11 | 1 | `flags` | 色彩/时钟等 |
| 12 | 4 | `max_bitrate_kbps` | 0=不限 |
| 16 | 4 | `min_bitrate_kbps` | ABR 下限；0=host 默认 1Mbps |
| 20 | 2 | `fec_max_pct` | 0..50；0=不支持 FEC |
| 22 | 2 | `max_fps` | 1..240；0=按 60 |

**features_ext 位**：

| bit | 名称 | 含义 |
|---|---|---|
| 0 | `MEDIA_DATAGRAM` | 支持 v2 媒体数据报（必需） |
| 1 | `LATEST_WINS` | 支持最新帧覆盖 |
| 2 | `FRAME_FEEDBACK` | 支持 MediaFeedback（0x84） |
| 3 | `CONGESTION_CONTROL` | 支持延迟梯度 CC |
| 4 | `FEC_XOR` | 支持 XOR FEC |
| 5 | `SESSION_CLOCK` | 支持 0x38 ClockSync |
| 6 | `PATCH_LAYER` | 支持补丁层 |
| 7 | `CONTENT_HINT` | 支持 0x39 ContentHint |
| 8 | `HDR` | 支持 HDR |
| 9 | `HEVC_444` | 支持 HEVC 4:4:4 |
| 10 | `H264_444` | 支持 H.264 4:4:4 |
| 11 | `AV1` | 支持 AV1 4:2:0 |
| 12 | `AV1_444` | 支持 AV1 4:4:4 |
| 13 | `HIGH_REFRESH` | 支持 >60Hz |
| 14 | `HW_DECODE` | 有硬件解码器 |
| 15 | `TEN_BIT` | 支持 10-bit |
| 16 | `MEDIA_ENCRYPTION` | 保留（v2.0 必须 0；v2.1 外层加密） |

17..31 保留；未知位必须忽略。

**codec_mask_ext 位**：0 LOSSLESS、1 JPEG、2 RAW、3 H.264、4 HEVC、5 AV1、6 HEVC 4:4:4、7 H.264 4:4:4、8 AV1 4:4:4。8..15 保留。

**flags 位**：0 HDR、1 10-bit、2 4:4:4、3 FEC、4 CC、5 ClockSync、6 Patch、7 低功耗/移动端。

`features_ext` 表示**能力**，`flags` 表示**本会话启用状态**；两者不一致时以 `features_ext` 为能力上限、`flags=0` 为不启用，不得仅凭 flags 启用对端未声明的能力。

**协商规则**：双方能力取交集；`MEDIA_DATAGRAM`、`LATEST_WINS`、`FRAME_FEEDBACK`、`PATCH_LAYER` 是 v2 媒体启动的**必要位**；缺任一 → 回退 v1。声明 `PATCH_LAYER` 必须同时声明至少一个块 codec（LOSSLESS/JPEG/RAW），否则视为缺少 PATCH_LAYER。`max_width/height` 取双方较小值；`max_refresh_hz` 0 归一为 60 后取较小值；`fec_max_pct` 取较小值；`max_fps` 的 0 先归一为 60，再取 `min(v1 Caps.max_fps(非零), MediaCaps.max_fps, ContentHint.max_decode_fps(非零))`。

**v2 视频选择**：只读 `MediaCaps.codec_mask_ext` 与 `features_ext`；v1 `Caps.codec_mask` 只用于 v1 路径。优先级 `AV1 > HEVC > H.264`，且必须满足对端 `HW_DECODE`/`HEVC_444`/`AV1_444` 等位；H.264 始终作为保底。4:4:4 只在双方都声明对应 bit 且 `flags` 的 4:4:4 位为 1 时启用。

### 5.3 UDP/TCP 多路复用

**demux 必须在 `UdpConn` 之前完成，且 relay 要先剥信封。** 直连 UDP 的第一个字节为 `kind`：`0x80..0x8F` 是 v2，`0x01..0x7F` 是 v1 可靠 UDP 命名空间（v1 DATA/ACK/PING/PONG 等）。v2 会话收到 0x01..0x7F 的包时，按 v1 可靠包交给 `UdpConn`（用于切换前后的 ACK/重传兜底）；0x80..0x8F 由 v2 媒体层处理，绝不进入 v1 消息解析。**relay 路径首字节是 `0x10/0x90` 信封**：必须先剥 `5B` 信封再按内层 kind 分流；`0x90` 在 demux 中只表示 relay 入站，不是 v2 kind。阶段 A 尚未切换 v2 framing 时，仍按 v1 可靠包读取。

| kind | 名称 | 载荷 |
|---|---|---|
| 0x80 | `CONTROL` | v1 可靠 UDP 包（完整内层：`0x01 DATA / 0x02 ACK / 0x03 PING ...`） |
| 0x81 | `MEDIA_VIDEO` | §5.4 MediaPacket（视频 AU 分片） |
| 0x82 | `MEDIA_PATCH` | §5.4 MediaPacket（补丁分片） |
| 0x83 | `MEDIA_FEC` | §5.5 FEC 包 |
| 0x84 | `MEDIA_FEEDBACK` | §5.6 Feedback |
| 0x85..0x8F | 保留 | 丢弃 |
| 0x90..0xFF | relay/保留 | relay 模式下为 5B 信封（先剥再分流）；直连模式丢弃 |

- 媒体包总长 ≤1200B（含 kind）；MediaPacket 载荷 ≤1155B；FEC 载荷 ≤1167B。控制包沿用 lrc-udp 的 1200B 分片上限，外层 kind 后总长 ≤1216B（仍低于 IP MTU 1500，不触发分片）。
- CONTROL 载荷是 v1 可靠 UDP 包；可靠逻辑（分片/ACK/NACK/RTO）不变。v2 媒体包**不进入** lrc-udp 的可靠窗口/ACK 状态。
- 阶段 B 的新控制消息必须用 `0x80 CONTROL`；`0x01..0x7F` 仅用于切换前/切换中的 v1 可靠包兼容（如 ACK 兜底），不得承载新的 v2 控制消息。
- TCP 回退：阶段 A 用 v1 `u32 len | message`；阶段 B 用 `u8 kind | u32 len | payload`，kind 取 0x80..；CONTROL 的 payload 是 v1 `Message` 字节（无可靠 UDP 包头），媒体 kind 的 payload 是 MediaPacket/FEC/Feedback。TCP 下媒体仍按 1155B 分片，客户端丢弃过期帧；不启用 CC（固定低码率/30fps）。
- relay 路径：relay 信封 `0x10/0x90 | tag(4) | inner v2 packet`；relay 只看到 0x10/0x90，v2 kind 在信封内。控制路径最大 `5+1216=1221B`，媒体路径最大 `5+1200=1205B`；仍低于 IPv4/IPv6 MTU，不额外分片。
- 未知 kind/长度非法：丢弃当前包，继续；不得断连。

### 5.4 MediaPacket（0x81/0x82）

固定 44 字节头 + 载荷（小端）：

| 偏移 | 宽度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 1 | `kind` | 0x81 视频 / 0x82 补丁（必须与 UDP 外层/TCP kind 一致） |
| 1 | 1 | `flags` | bit0 KEY、bit1 ANCHOR（仅 PATCH 锚点 keyframe）、bit2 444、bit3 HDR、bit4 10BIT、bit5 EOS、bit6 FEC_PROTECTED、bit7 ENCRYPTED（v2.0 必须 0） |
| 2 | 4 | `media_id` | 见 §5.1；由 `ServerHello.nonce_s` 派生 |
| 6 | 4 | `frame_id` | 会话内单调；视频/补丁共用 |
| 10 | 4 | `base_frame_id` | 补丁基底 frame_id（当前基底视频帧，必须非 0）；视频为 0 |
| 14 | 2 | `frag_index` | 0..frag_count-1 |
| 16 | 2 | `frag_count` | 1..8192 |
| 18 | 4 | `frame_bytes` | 本帧编码后总字节数；≤8MiB |
| 22 | 8 | `capture_ts_us` | host 单调微秒 |
| 30 | 8 | `send_ts_us` | host 发送时刻（pacing 后） |
| 38 | 2 | `payload_len` | ≤1155 |
| 40 | 2 | `fec_m` | 本帧 FEC 块数；0=无 FEC |
| 42 | 2 | `reserved` | 必须 0 |

**视频载荷**：H.264/HEVC 为 Annex-B 访问单元（AU）的字节片段；AV1 为 low-overhead bitstream format（length-delimited OBU）的 AU。`KEY` 表示 IDR/IRAP；`ANCHOR` 表示 PATCH 状态的锚点 keyframe（客户端替换基底但不进入 VIDEO）；`444/HDR/10BIT` 与编码配置一致；视频帧 `base_frame_id` 必须为 0。`EOS` 表示会话结束前最后一帧；`FEC_PROTECTED` 表示本帧有 parity 保护。
**补丁载荷**：补丁 blob 的字节片段；blob 格式：

```
u16 tile_count
tile_count × {
  u32 idx          // tile 索引：y * tiles_x + x
  u8  codec        // 0 LOSSLESS, 1 JPEG, 2 RAW
  u16 w
  u16 h
  u32 len
  u8  data[len]
}
```

`data` 是 `lrc_codec::encode_block` 的**完整输出**（含内部 `mode/w/h` 头）；blob 的 `w/h` 必须与内部头一致，不一致则整块丢弃。这样补丁层不需要新增“无头”codec 接口。

约束：
- `kind` 必须与 UDP 外层/TCP kind 一致；`media_id` 必须是 §5.1 定义的值。
- `frag_count` 必须 >0；`frag_index < frag_count`；`frame_bytes` 必须 >0；`frag_count` 必须等于 `ceil(frame_bytes / 1155)`；所有分片的 `frame_id/frag_count/frame_bytes/fec_m` 必须一致，否则整帧丢弃。
- 单帧编码后 ≤8MiB（`MAX_MEDIA_FRAME = 8*1024*1024`）；超过则降 QP/分辨率，不拆成两个逻辑帧。
- 除最后一片外，每个数据片载荷**必须**填充到 1155B；最后一片长度 = `frame_bytes - (frag_count-1) * 1155`，必须 ≥1 且 ≤1155。FEC parity 以 1155B 为固定长度计算；接收端按 `frame_bytes` 截断恢复后的 AU。
- 补丁：`base_frame_id` 必须非 0 且指向当前基底视频帧；补丁不推进基底。host 维护 `dirty_pending`，每帧补丁重发**自基底以来尚未确认的脏 tile**；丢一个补丁后下一帧自然补齐，不累积无界脏集合。
- `ANCHOR` 只允许出现在视频帧（kind=0x81），且必须同时 `KEY=1`；补丁帧必须 0。非 PATCH 状态的普通 keyframe 必须不带 `ANCHOR`。
- `frame_id` 回绕按模 2³² 比较；旧帧（差值 > 2³¹）直接丢。
- 接收端只保留最新未完成帧；新 `frame_id` 到达时，旧未完成帧丢弃（除非旧帧是关键帧且仍在 deadline 内，可保留 1 个）。

### 5.5 FEC 包（0x83）

XOR FEC：把一帧的 `n` 个数据分片按 `i mod m` 分到 `m` 个块，每个块生成 1 个 parity 分片；每块最多恢复 1 个丢片。

固定 32 字节头 + 载荷：

| 偏移 | 宽度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 1 | `kind` | 0x83 |
| 1 | 1 | `media_kind` | 0x81/0x82 |
| 2 | 1 | `flags` | 保留（必须 0） |
| 3 | 1 | `reserved` | 0 |
| 4 | 4 | `media_id` | — |
| 8 | 4 | `frame_id` | — |
| 12 | 2 | `block_start` | 首片索引（= parity_index） |
| 14 | 2 | `block_count` | 该块数据片数 |
| 16 | 2 | `parity_index` | 0..m-1 |
| 18 | 2 | `fec_m` | 总块数 |
| 20 | 8 | `send_ts_us` | 发送时刻 |
| 28 | 2 | `payload_len` | ≤1167 |
| 30 | 2 | `reserved` | 0 |

- `m = min(clamp(ceil(n * fec_pct / 100), 0, n/2), 256)`；`fec_pct` 由 CC 决定（默认 10%，弱网最高 30%）；单帧 FEC 块数上限 256，超过时降低 FEC 覆盖而不是发无限 parity。
- `n * fec_pct` 必须用 u32 中间量计算（n≤8192、pct≤50，最大 409600），不得用 u16。
- `n < 4` 时默认 `m=0`（避免 50% 级开销）；仅关键帧且 `fec_max_pct` 允许时才可为小帧启 FEC。
- 数据片 `i` 属于块 `i mod m`；parity `j` 覆盖 `j, j+m, j+2m, ...`；`block_start=j`、`block_count=ceil((n-j)/m)`。
- parity 载荷长度 = 该块数据片最大长度；短片按 0 填充。接收端按 XOR 恢复任意一个缺失片。
- `fec_m=0` 表示本帧无 FEC；未知/非法 FEC 包丢弃。
- FEC 只保护媒体载荷，不保护控制通道；FEC 开销计入 CC 目标码率。
- `fec_m` 必须与 MediaPacket 头中的 `fec_m` 一致；否则该 FEC 包丢弃。
- `media_kind` 必须与对应 MediaPacket 的 `kind` 一致。

### 5.6 MediaFeedback（0x84）

客户端→host，不可靠，默认 50ms 一次（最大 20Hz；关键帧丢失可立即发）。固定 50 字节：

| 偏移 | 宽度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 1 | `kind` | 0x84 |
| 1 | 1 | `flags` | bit0 keyframe_missing、bit1 recovering、bit2 degraded |
| 2 | 4 | `feedback_seq` | 单调递增；host 丢弃比已见更旧的 feedback |
| 6 | 4 | `media_id` | — |
| 10 | 4 | `frame_id` | 最新**已应用**媒体帧（视频或补丁） |
| 14 | 4 | `highest_seen` | 已见最高 frame_id |
| 18 | 8 | `recv_bytes` | 累计接收媒体字节 |
| 26 | 4 | `recv_bitrate_bps` | 最近 1s 接收码率 |
| 30 | 4 | `delay_gradient_us` | 最近到达间隔的延迟梯度 EWMA（有符号） |
| 34 | 2 | `loss_permille` | 最近 1s 丢片率（0..1000） |
| 36 | 2 | `fec_recovered` | 最近 1s FEC 恢复片数（饱和） |
| 38 | 2 | `decode_ms` | 最近一帧解码耗时 |
| 40 | 2 | `present_ms` | 最近一帧呈现耗时 |
| 42 | 2 | `display_hz` | 客户端显示刷新率 |
| 44 | 2 | `target_fps` | 客户端期望帧率 |
| 46 | 2 | `fec_observed_pct` | 当前接收 FEC 百分比 |
| 48 | 2 | `late_drop` | 最近 1s 因 deadline 丢弃的帧数（饱和） |

- `loss_permille` 为 1s 丢片率（0..1000，只统计媒体数据片，分母为应到数据片；FEC 恢复的片不算丢）；`fec_recovered` 为 1s 恢复片数，饱和；`late_drop` 为 1s deadline 丢帧数；`feedback_seq` 用于丢弃乱序旧反馈。
- `delay_gradient_us` 由媒体包 `send_ts_us` 与本地到达时间计算；时钟偏移不影响梯度。
- host 每收到一个 feedback 更新 CC；`feedback_seq` 比已见更旧的丢弃；`recv_bitrate_bps` 用于校准。
- feedback 丢失由下一条覆盖；不得重传。

### 5.7 控制消息

| ID | 方向 | 名称 | 载荷 | 说明 |
|---|---|---|---|---|
| 0x0A | 双向 | MediaCaps | §5.2，24B | v2 能力；必须交换 |
| 0x19 | C→H | KeyframeRequest | `reason:u8, base_frame_id:u32` | reason：0 模式切换/进入视频、1 丢包、2 显示变化、3 手动 |
| 0x38 | 双向 | ClockSync | `kind:u8, reserved:u8, seq:u32, t0..t3:u64`（38B） | NTP 式四时间戳；Client 发起，Host 回 |
| 0x39 | C→H | ContentHint | `display_hz:u16, preferred_fps:u16, max_decode_fps:u16, flags:u8, reserved:u8`（8B） | flags：bit0 文本优先、bit1 HDR、bit2 4:4:4 优先、bit3 低功耗 |
| 0x3A | C→H | MediaControl（可选） | `kind:u8, value:u32`（5B） | kind：0 码率 bps、1 帧率、2 分辨率 `(w<<16)+h`、3 编码器 tag |
| 0x17/0x18 | — | 保留 | — | 不得占用 |

`ClockSync`（payload 38B，线上 39B）：

- `kind=0` request：客户端填 `t0`，`t1/t2/t3=0`，填 `seq`；host 原样回显 `t0/seq`，填 `t1=host 接收`、`t2=host 发送`，`t3=0`；客户端收到 response 时填本地 `t3`。
- `kind=1` response：`seq` 必须与 request 一致；不一致丢弃。
- `rtt = (t3 - t0) - (t2 - t1)`；`offset = ((t1 - t0) + (t2 - t3)) / 2`，定义为 **host_clock - client_clock**（host 用 QPC/单调微秒，client 用本地单调微秒）。
- 每 30s 或重连后重做；取最近 8 个样本中 RTT 最小者作为 offset 基准，其余做 EWMA。ClockSync 失败不阻塞媒体，只把 `e2e` 标为 unknown。
- `capture_ts_us`/`send_ts_us`/`t1`/`t2` 必须在同一 host 单调时钟域；`t3`/呈现时间在同一 client 单调时钟域。
- 每帧 e2e：`e2e_ms = (t_present_client - (capture_ts_us - offset)) / 1000`；不要用 `(t3-t0)-rtt/2` 代替每帧 e2e（那只是一次探针的单向时延）。

`VideoFrame(0x10)`、`VideoAu(0x14)`、`VideoAck(0x13)` 保留 v1 语义；v2 会话**不得**用它们承载媒体。

### 5.8 兼容与未知消息

- v1 对端不发/不认 `MediaCaps`；`ServerHello.version=1` 直接走 v1 路径。v2 会话若 500ms 内缺少 MediaCaps，则关闭连接、由客户端以 version=1 重连一次（不在同一会话内切媒体路径）。
- v1 路径的 30fps、8MB 流控、`VideoFrame/VideoAu` 行为不变；v2 不复用这些字段。
- 未知消息/未知 kind/未知扩展位：丢弃或忽略，不断连。
- v2 新增字段只能追加；固定头长度变化必须升 `PROTO_VERSION`。
- 消息 ID 只增不改，废弃 ID 不复用。

### 5.9 安全边界

- v2 媒体包/反馈包是**明文**；`media_id` 只用于关联，不是 MAC。会话 HMAC 只保护握手/身份，不保护媒体内容。
- v2.0 假定 P2P 直连或可信 relay；在不可信 relay/公网转发上必须提示用户，或等待 v2.1 的外层加密。不得把"媒体明文"宣称为安全。
- 预留扩展：`MediaPacket.flags` bit7 = `ENCRYPTED`（v2.0 必须 0）；`MediaCaps.features_ext` bit16 = `MEDIA_ENCRYPTION`（保留，v2.0 必须 0）。未来加密方案为每包 AES-GCM + 会话密钥，具体在 v2.1 RFC 定义。
- 媒体包无单独重放保护；接收端按 `frame_id` 单调/会话范围丢弃明显旧包。恶意注入/丢弃属于现有威胁模型，v2 不降低安全基线，但不新增认证。

---

## 6. Host 管线

### 6.1 采集

统一接口（平台实现可隐藏句柄细节）：

```rust
pub struct CapturedFrame {
    pub gpu: GpuFrame,          // D3D11 纹理 / DMA-BUF / CPU BGRA 回退
    pub dirty: Vec<Rect>,       // 帧空间坐标
    pub cursor: Option<CursorSnapshot>,
    pub capture_ts_us: u64,     // QPC 单调微秒
    pub full: bool,
    pub hdr: bool,
}

pub trait Capturer {
    fn capture(&mut self, timeout: Duration) -> CaptureResult<Option<CapturedFrame>>;
    fn set_region(&mut self, region: Rect) -> CaptureResult<()>;
    fn size(&self) -> (u32, u32);
}
```

GpuFrame 是平台不透明句柄；CPU 回退才使用 `Cpu(BGRA)`。采集器不得在热路径做整帧回读。

**Windows**
- 全屏 SDR/HDR 主路径：DXGI Desktop Duplication；`AcquireNextFrame` 使用 1ms 超时 + 定时器，不做 2ms 忙轮询；无新帧时复用缓存，不产生空帧。
- 窗口/HDR/混合 GPU/DDA 失败：WGC 回退；`DirtyRegionMode` + `MinUpdateInterval` 按目标帧率设置；窗口捕获必须支持视口。
- 采集产物：`GpuFrame`（D3D11 纹理）、`dirty: Vec<Rect>`、`cursor`、`capture_ts_us`、`full/hdr/10bit`。
- 禁止 CPU 回读整帧；分类器只做 tile 采样/哈希。

**Linux**
- X11：SHM + XDamage；保留 `LRC_NO_SHM` 回退；补 XDamage 减少全屏哈希。
- Wayland：PipeWire DMA-BUF + portal；DMA-BUF 直接导入 VAAPI/NVENC；显式同步（SyncObj/ timeline）。
- 采集线程按显示刷新率取帧；无新帧不发送。

### 6.2 分类/差分

- 64×64 tile 网格；只对 dirty rect 覆盖的 tile 计算哈希；`motion_ratio` 来自变化 tile 数。
- 文本检测：tile 内每 4 像素采样，统计水平/垂直高对比边；`text_score` 高的 tile 加入 `text_tiles`。
- 视频检测：颜色数 > 256 或 `motion_ratio > 0.45` 且 `text_score` 低。
- 分类结果只决定模式与 ROI，不改变像素；不得因为分类额外拷贝整帧。

### 6.3 编码器

**接口（新 `lrc-video`）**

```rust
pub struct EncoderConfig {
    pub codec: Codec,          // H264 | HEVC | AV1
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub qp: u8,
    pub gop: u32,              // 0 = 无限；默认 2s
    pub color: ColorFormat,    // 420 | 444 | 10bit
    pub preset: Preset,        // P1/ULL
    pub intra_refresh: bool,
    pub roi: Option<RoiMap>,   // 文本 tile
}

pub struct EncodedAu {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub capture_ts_us: u64,
    pub encode_ms: u16,
}

pub trait VideoEncoder: Send {
    fn configure(&mut self, cfg: EncoderConfig) -> VideoResult<()>;
    fn submit(&mut self, frame: &GpuFrame, meta: FrameMeta) -> VideoResult<()>;
    fn poll_au(&mut self) -> VideoResult<Option<EncodedAu>>;
    fn request_keyframe(&mut self) -> VideoResult<()>;
    fn set_bitrate(&mut self, bps: u32) -> VideoResult<()>;
    fn set_quality(&mut self, qp: u8) -> VideoResult<()>;
    fn request_resolution(&mut self, w: u32, h: u32) -> VideoResult<()>;
    fn stats(&self) -> EncoderStats;
    fn shutdown(&mut self);
}

pub trait VideoDecoder: Send {
    fn configure(&mut self, cfg: DecoderConfig) -> VideoResult<()>;
    fn decode(&mut self, au: &[u8]) -> VideoResult<Option<GpuFrame>>;
    fn stats(&self) -> DecoderStats;
    fn shutdown(&mut self);
}
```

`frame_id` 由 host pipeline 统一分配（视频/补丁共享序列），不由编码器决定。`request_resolution` 触发的重配必须产生新 IDR/SPS；客户端按新 SPS 缩放，frame_space 不变。

**实现要求**
- 进程内硬件编码：NVENC（Windows/Linux）、AMF（Windows）、QSV（Windows/Linux）、VideoToolbox（macOS，后续）、VAAPI（Linux）。
- 零拷贝：D3D11 纹理注册为 NVENC/AMF/QSV 输入；Linux DMA-BUF 导入 VAAPI/NVENC；不得每帧 `map` 回读。
- 低延迟参数：P1/ULL、CBR、单帧 VBV/HRD、无 B 帧、GOP 2s、`intra_refresh` 开启、无 lookahead。
- IDR：`request_keyframe()` 走编码器 API；**禁止**通过重启进程/重建编码器实现。
- `intra_refresh` 与按需 IDR 可能冲突：启动时探测编码器能力；若二者不能同时满足，**优先按需 IDR**，关闭 intra_refresh 或使用短 GOP，并在 `--stats` 记录 `intra_refresh=on|off`。
- 编码线程单槽邮箱：新帧覆盖旧帧；keyframe 不得被覆盖。
- 输出队列 ≤2 帧；满时丢最旧 P 帧并计数；keyframe 不丢。
- 编码失败：本会话降级到软件编码（x264/OpenH264）或补丁模式；不得崩溃/静默黑屏。
- 动态码率：`set_bitrate` 必须在不重建编码器的前提下生效；不支持时在下一个 keyframe 重配。

### 6.4 补丁层

- 补丁层复用 `lrc-codec` 的块编码（LOSSLESS/JPEG/RAW），但只对脏 tile 编码。
- 补丁帧的 `frame_id` 递增，`base_frame_id` **必须非 0**，等于当前基底视频帧的 `frame_id`；补丁不推进基底。
- 补丁速率 ≤ 显示刷新率；每帧最多一个补丁帧；无变化不发。
- host 维护 `dirty_pending`（自基底以来**尚未被 feedback 确认**的脏 tile 集合）；每个补丁帧重发该集合的完整快照（不只是上一帧的增量），客户端按 tile 幂等覆盖。
- host 用 feedback `frame_id` 确认补丁：收到 `feedback.frame_id >= 补丁 frame_id` 后，把这些 tile 从 `dirty_pending` 移除；集合为空时**不再发包**（零变化零发送）。未确认则在 100ms 后重发同一快照，直到确认或进入锚点流程。
- 确认按每个 tile 当前内容首次成功发送的帧号判断，使用协议的回绕比较。同内容重发保留首发帧号。像素再次变化后，旧反馈不能清除新内容，即使新补丁还未发出。
- 补丁优先级：`text_tiles` 优先；单帧补丁编码后 >8MiB 时放弃该补丁帧并请求新锚点 keyframe（不拆成多个逻辑帧）。
- 补丁丢失/基底不匹配：客户端请求 keyframe；host 发新 `ANCHOR` keyframe，客户端替换基底后继续补丁。
- 视频→补丁切换：`REFINE` 状态先发一轮覆盖全部脏 tile 的补丁，再进入 `PATCH`；客户端在补丁到达前继续显示视频最后一帧。
- 补丁→视频：`VIDEO_PENDING` 继续发补丁；keyframe 到达后客户端替换基底，补丁停止。
- 锚点 keyframe：仅当 `dirty_pending` 非空，且满足“最老脏 tile 超过 2s / 脏 tile >50% / 补丁编码 >8MiB”之一时发送；必须带 `ANCHOR`（且 `KEY=1`）。发送后**暂停补丁**，等 `feedback.frame_id >= anchor frame_id` 确认后才清空 `dirty_pending`、把 `base_frame_id` 切到新帧；客户端收到 `ANCHOR` 后替换基底但留在 `PATCH`。500ms 未确认则重发同一 `ANCHOR`，不得提前清空或切 base。确认后必须把 `text_tiles` 重新加入 `dirty_pending`，用一轮文字补丁恢复锚点 keyframe 丢掉的高频细节。

### 6.5 发送/FEC/pacing

- 编码 AU 按 1155B 分片；`frag_count` 写入每个分片。
- FEC：默认 10%；丢包 >5% 升到 20%，>10% 升到 30%；keyframe 额外 +5%（不超过 `fec_max_pct`）。
- pacing：令牌桶，5ms 窗口；目标 `bitrate_bps * 1.05`；keyframe 允许 2× 突发但必须在 5ms 内平滑。
- 补丁/ANCHOR 等大帧同样过 pacer（8–20Mbps 可配）；客户端 deadline 必须计入其传输预算（§7.1），不得把正常 pacing 计为 `late_drop`。
- 媒体队列：≤2 帧；满时丢最旧 P；keyframe 等待队列空或丢弃旧 P 后发送。
- 每包写 `send_ts_us`；`capture_ts_us` 来自采集。
- 发送失败：媒体丢包不重连；连续 500ms 无成功发送 → 触发路径降级/重连。

### 6.6 弱网/降级

| 条件 | 动作 |
|---|---|
| 过载（延迟梯度/丢包/late_drop/RTT>300ms） | 由 §8.2 统一降 target；`step` 按 §8.3 推进，禁止另写阈值 |
| 丢包 >5% | §8.2 提升 FEC（≤`fec_max`）并降 target；不得超出 cap |
| 丢包 >10% 持续 2s | §8.2 将 FEC 提到 30%（若 cap 允许）；`step` 至少推进一档 |
| 关键帧连续丢失 2 次 | `step` 推进一档 + 请求新 IDR；仍失败 → `step 4` |
| `step 4` | 补丁模式：低帧率锚点 keyframe + 无损/JPEG 补丁；保 UI 可读，不强行 60fps 视频 |

降级顺序**必须**与 §8.3 的 `step 0→4` 完全一致（QP → 分辨率 → 帧率 → 补丁），禁止先降帧率再降分辨率，禁止在 §6.6 复制一套阈值。

---

## 7. Client 管线

### 7.1 接收/重组/FEC

- 收包线程按 `(media_id, media_kind, frame_id)` 分组；校验所有分片的 `frag_count/fec_m` 一致。
- FEC：按 `i mod m` 分块；每块缺 1 片时 XOR 恢复；缺 ≥2 片则该帧不完整。
- 完整性：收到 `frag_count` 个数据片（或 FEC 恢复后）→ 帧完整。
- 最新帧覆盖：只保留 1 个未完成视频帧；新 `frame_id` 到达时丢弃更旧未完成帧（关键帧可保留 1 个）。
- 重排窗口 ≤1 帧（`--jitter`）：只用于纠正轻微乱序，不形成呈现排队；latest-wins 队列仍为 1。
- 过期帧：`deadline_ms = max(2*frame_interval_ms, 40 + rtt_ms/2 + jitter_ms)`；`jitter_ms = ewma(|delay_gradient_us|)/1000`，上限 50ms。有时钟 offset 时，把 `capture_ts_us - offset` 换成 client 时钟后与 `now_client` 比较；无 offset 时用本地首片到达时刻 + deadline。超期帧计入 `late_drop`，不阻塞后续帧。
- **pacing 预算**：补丁帧与 ANCHOR 关键帧的 deadline 额外加 `frame_bytes * 8 / 8_000_000` 秒（host 最小 pacing 速率 + 余量）；否则 host 按 §6.5 正常 pacing 的大补丁会被客户端误判 `late_drop`。普通 P 帧不加该预算。
- 补丁包单独重组，按 `frame_id` 顺序应用；`base_frame_id` 必须非 0 且等于当前基底视频帧；不匹配或无基底则丢弃并请求 keyframe（reason=loss）。应用成功后把 feedback `frame_id` 更新为该补丁帧，供 host 确认/重发。
- 统计：`late_drop`、`fec_recovered`、`queue_ms`、`recv_fps`。

### 7.2 解码

- 硬件解码优先：D3D11VA（Windows）、VAAPI（Linux）、VideoToolbox（macOS 后续）。
- 输入 Annex-B AU；输出 GPU 纹理（NV12/P010/BGRA），直接给呈现器；不读回 CPU。
- 解码队列 ≤1；新帧到达时丢旧 P 帧；keyframe 优先。
- 解码耗时 > 1.5×帧间隔：降分辨率或丢帧，记录 `decode_ms`；连续 3 次 → 请求降档。
- 解码失败：丢弃该 AU，进入 `RECOVER`，请求 keyframe；不得清空最后一帧。
- 软件回退：CPU 解码仅在无硬解时使用；1080p60 软解不达标时自动降 720p/30fps 并标记 `degraded`。

### 7.3 呈现

- D3D11 flip model：`DXGI_SWAP_EFFECT_FLIP_DISCARD`、`BufferCount=2`、`CreateSwapChainForHwnd`；创建 `FRAME_LATENCY_WAITABLE_OBJECT`，`SetMaximumFrameLatency(1)`。
- 每帧 `Present(1, 0)` 与 vblank 对齐；全屏/无遮挡时启用 DirectFlip；窗口模式允许 DWM 合成但不排队。
- 补丁合成：视频基底纹理 + 补丁纹理（或直接 update 子区域）；本地光标最后合成。
- 视频按 SPS 的 `encode_size` 解码，再缩放/letterbox 到 `frame_space`；补丁与输入始终使用 `frame_space`，因此 CC 降分辨率不会改变鼠标映射或补丁网格。
- 最新帧：呈现线程只取最新完整帧；不得为追帧排多个 `Present`。
- 高刷：`display_hz` 60/120/144；若解码/呈现跟不上，保持 60fps 稳定，不半速抖动。
- 统计：`present_ms`、`jank_pct`、`present_fps`、`e2e_ms`。

### 7.4 输入/光标

- 输入走可靠控制通道，立即发送；不得等待视频帧/编码器。
- 本地光标：`CursorShape` 缓存 + `CursorPos` 本地合成/预测；光标位置更新 ≥60Hz；不与视频补丁抢锁。
- 输入坐标使用帧空间局部坐标；切显示器/窗口时按 origin 映射。
- 输入丢包由可靠控制通道重传；输入延迟目标 ≤ 网络 RTT + 1 帧。

### 7.5 恢复

- 3 个帧间隔无完整帧 → 发 `KeyframeRequest`（reason=loss）。
- 500ms 无 keyframe → 重发 `KeyframeRequest(reason=loss)` + `MediaControl` 降档；保持最后帧。v2 不使用 `RequestFull`。
- 1s 无恢复 → 触发路径降级（relay→tcp）或重连；UI 显示"弱网/降级"，不黑屏。
- 会话时钟未校准时，deadline 用本地队列年龄代替；不得用跨机 `GetTickCount64` 直接相减。

---

## 8. 拥塞控制与自适应

### 8.1 输入信号

每 50ms 的 `MediaFeedback` + 本地发送统计：
- `delay_gradient_us`：到达间隔的一阶差分 EWMA（α=0.1）。
- `loss_permille`：客户端在 1s 窗口内统计的丢片率（0..1000）。
- `recv_bitrate_bps`：客户端 1s 接收码率。
- `encode_ms`、`send_queue_ms`、`rtt`。

### 8.2 算法（必须可实现）

```text
// 输入：min_bps/max_bps/fec_max 来自 MediaCaps；base_qp/max_qp 来自编码器
state = Hold
min_bps = if min_bitrate_kbps == 0 { 1_000_000 } else { min_bitrate_kbps*1000 }
max_bps = if max_bitrate_kbps == 0 { 100_000_000 } else { max_bitrate_kbps*1000 }
target_bps = clamp(4_000_000, min_bps, max_bps)
fec_max = fec_max_pct       // 来自 MediaCaps，0..50
fec_pct = min(10, fec_max)  // fec_max=0 时禁用 FEC
qp = base_qp
step = 0                 // 0:1080p60 1:1600x900 2:720p60 3:720p30 4:patch
fps = negotiated_target_fps   // 默认 60；ContentHint/MediaCaps 可给 120
consecutive_good = 0
last_target_change = now - 1s
last_step_change = now - 5s
last_frame_bits: u64
last_frame_is_key: bool
last_frame_id: u32
rtt_ms: u32
last_loss: f64 = 0.0
last_evaluated_frame_id: u32 = 0
keyframe_losses: u32 = 0

on_feedback(f):
  grad = ewma(f.delay_gradient_us, alpha=0.1)
  loss = f.loss_permille / 1000.0
  last_loss = loss
  if loss > 0.10: fec_pct = min(fec_max, 30)
  else if loss > 0.05: fec_pct = min(fec_max, 20)
  if grad > 12_500 or loss > 0.05 or f.late_drop > 0 or rtt_ms > 300:
      state = Decrease; consecutive_good = 0
  else if grad < 0 and loss < 0.01 and f.late_drop == 0:
      consecutive_good += 1
      if consecutive_good >= 2: state = Increase
  else:
      state = Hold; consecutive_good = 0
  if f.flags.keyframe_missing: keyframe_losses += 1 else: keyframe_losses = 0
  if keyframe_losses >= 2:
      step = min(4, step + 1); apply_step(step); keyframe_losses = 0

every 200ms:
  if state == Decrease and now - last_target_change >= 200ms:
      target_bps = max(min_bps, target_bps * 0.85)
      if last_loss > 0.05: fec_pct = min(fec_max, fec_pct + 5)
      last_target_change = now
  else if state == Increase and consecutive_good >= 2
          and now - last_target_change >= 1s:
      target_bps = min(max_bps, target_bps * 1.05)
      if last_loss < 0.01: fec_pct = max(5, fec_pct - 1)
      last_target_change = now

  // 预算：FEC 从 target 中扣除；fps 至少 1 防止除零
  video_bps = target_bps * (1.0 - fec_pct / 100.0)
  frame_budget_bits = video_bps / max(fps, 1)
  if last_frame_id != last_evaluated_frame_id:
      if last_frame_is_key:
          over = last_frame_bits > 3.0 * frame_budget_bits
      else:
          over = last_frame_bits > 1.5 * frame_budget_bits
      if over:
          if qp < max_qp: qp += 2
          else if step < 4: step += 1; apply_step(step)
      last_evaluated_frame_id = last_frame_id

  // 目标码率阈值只作为“至少降到此档”的下限；顺序固定 step 0..4
  if target_bps < 3_000_000 and step < 1: step = 1; apply_step(step)
  if target_bps < 2_000_000 and step < 2: step = 2; apply_step(step)
  if target_bps < 1_500_000 and step < 3: step = 3; apply_step(step)
  if target_bps < 1_000_000 and step < 4: step = 4; apply_step(step)

  // 恢复：连续 2 个无过载 feedback 且稳定 5s，才升一档
  if state == Increase and step > 0 and consecutive_good >= 2
          and now - last_step_change >= 5s:
      step -= 1; last_step_change = now; apply_step(step)
```

约束：
- `target_bps` 不得低于 `min_bps`；`fps` 不得低于 30（补丁模式除外）。
- `last_target_change` 只在 target 实际变化时更新；`last_step_change` 只在 step 实际变化时更新。禁止每 200ms 无条件刷新，否则升档分支不可达。
- 每次降档后至少 1s 不再升 target；升 step 必须连续 2 个 feedback 无过载/丢包且稳定 5s（滞回）。
- FEC 开销计入 `target_bps`：`video_bps = target_bps * (1 - fec_pct/100)`；`frame_budget_bits` 用扣除 FEC 后的 `video_bps`。
- keyframe 预算 = 3× `frame_budget_bits`；P 帧 1.5×；超出时先加 QP，再加 step。
- `fps` 参与除零保护；补丁模式 `fps` 仍保留 1–5 的锚点 keyframe 节奏。
- `last_frame_bits`/`last_frame_is_key` 由编码器 stats 提供；`rtt_ms` 由控制 Ping/Pong 提供；每 200ms 读取一次。
- 所有决策必须记录 `cc_state`、`target_bps`、`qdelay_ms`、`loss_permille`、`fec_pct`。

`apply_step(step)` 的唯一映射：

| step | 编码尺寸 | fps | 说明 |
|---|---|---|---|
| 0 | 1920×1080 | 60 | QP 重置 base；请求 IDR |
| 1 | 1600×900 | 60 | 请求 IDR；补丁仍在 frame_space 上 |
| 2 | 1280×720 | 60 | 请求 IDR |
| 3 | 1280×720 | 30 | 仅在 target <1.5Mbps 使用 |
| 4 | 1280×720 | 1–5（锚点） | 停全帧视频；只发锚点 keyframe + 补丁 |

> 120Hz 会话：step 0–2 使用 120fps，step 3 用 30fps；其余不变。帧率始终不超过 `ContentHint`/`MediaCaps` 协商值。

`apply_step` 必须同时更新 `qp=base_qp`、`fps`（按上表）、`last_step_change=now`，并请求新 IDR；任何直接修改 `step` 的分支都必须调用它，不得只改 step 而留下旧 fps/QP。

### 8.3 降级顺序

固定阶梯（§8.2 的 `step`）：

1. `step 0`：1080p60，QP 从 base 到 max；
2. `step 1`：1600×900 60fps，QP 重置到 base；
3. `step 2`：1280×720 60fps；
4. `step 3`：1280×720 30fps（仅在 target <1.5Mbps）；
5. `step 4`：补丁模式（低帧率锚点 keyframe + 无损/JPEG 补丁，不要求 60fps 视频）；
6. 路径降级/重连（最后手段）。

任何情况下不得先降帧率再降分辨率；不得通过关闭补丁层来省带宽（补丁层是文字清晰度的保证）。§6.6 的弱网表必须引用同一 `step` 定义，不得另写阈值。

> **平台差异（2026-12-11，LRC-010）**：Linux 被控端 VIDEO 态把 CC 的 `target_bps` 落地为编码器码率——变化 <20% 且距上次 <2s 不重启，重启后首帧为 IDR（`--video-bitrate` 为初始值）；`step` 仍只记录，不调采集分辨率/尺寸。PATCH 态 FEC 由独立控制器调节（进入补丁重置 10%，按 feedback 丢包升降，无丢包约 3s 后回落，下限 5%、上限 `min(fec_max_pct,50)`）。Windows 被控端按本节实现完整阶梯；Linux 后续接入分辨率档时须复用本节同一滞回，不得另写阈值。

---

## 9. 观测量与日志

### 9.1 Host stats（每秒一行，key=value）

```
t=12.0 mode=video codec=hevc res=1920x1080 fps_target=60 fps_sent=59.4
bitrate_kbps=7840 target_kbps=8000 capture_ms_p95=3.2 encode_ms_p95=6.1
submit_drop=0 send_queue_ms=4 cc_state=Hold qdelay_ms=18 loss_permille=0
fec_pct=10 fec_recovered=0 keyframe_reqs=1 mode_switch_ms=0
```

必备：`mode/codec/res/fps_target/fps_sent/bitrate/target/capture_ms/encode_ms/submit_drop/send_queue_ms/cc_state/qdelay/loss/fec_pct/fec_recovered/keyframe_reqs`。

### 9.2 Client stats（每秒一行）

```
fps_recv=60 fps_present=60 decode_ms_p95=4.2 present_ms_p95=1.8
e2e_ms_p95=32.4 jank_pct=0.0 late_drop=0 fec_recovered=0 queue_ms=1.2
display_hz=60 mode=video res=1920x1080 recv_kbps=7820 rtt_ms=18
```

必备：`fps_recv/fps_present/decode_ms/present_ms/e2e_ms/jank_pct/late_drop/fec_recovered/queue_ms/display_hz/mode`。

### 9.3 会话时钟

- 每帧 e2e 用 `e2e_ms = (t_present_client - (capture_ts_us - offset)) / 1000`，取 p50/p95/p99；`ClockSync` 探针的 `(t3-t0)-rtt/2` 只是链路单程估计，不能代替每帧 e2e。
- 未校准时 `e2e_ms=unknown`；不得显示跨机 `GetTickCount64` 相减的假值。
- 统计只写原子/无锁结构；热路径不得 `println!`/加锁。

---

## 10. 配置默认值

| 端 | 参数 | 默认 | 说明 |
|---|---|---|---|
| Host | `--fps` | 60 | 目标帧率；v2 不允许默认 30 |
| Host | `--min-fps` | 30 | 降级下限（补丁模式除外） |
| Host | `--display-hz` | auto | 采集节拍；默认跟随显示器 |
| Host | `--codec` | auto | AV1>HEVC>H264（按硬件/对端 caps） |
| Host | `--fec` | auto | 10% 起，5–30% 动态 |
| Host | `--cc` | on | 延迟梯度 CC |
| Host | `--resolution` | auto | 采集原生；按 CC 降档 |
| Host | `--text-mode` | auto | 补丁层 + ROI |
| Host | `--max-bitrate` | 0 | 0=按 CC/链路 |
| Client | `--fps` | 60 | 请求帧率 |
| Client | `--display-hz` | auto | 呈现刷新率 |
| Client | `--decode` | auto | 硬解优先 |
| Client | `--jitter` | auto | 0–1 帧重排窗口；不增加呈现排队 |
| Client | `--present` | flip | flip/waitable；GDI 仅兜底 |
| Panel | 帧率档 | 60/120 | 不再隐藏 30 默认 |
| Panel | 编码偏好 | auto | 可强制 H.264/HEVC/AV1 |
| Panel | 文本优先 | on | 补丁层/ROI |

> v2 CLI 新增 `--codec/--cc/--fec/--min-fps/--display-hz`；现有 `--video` 作为 `--codec` 的兼容别名保留。`--fps` 在 v2 中表示目标帧率（默认 60），不再是"块模式上限"。
> 同一二进制服务 v1 客户端时，仍使用 v1 的 30fps 默认（按 `ServerHello.version` 分支），不得因为 v2 默认 60 而改变 v1 行为。

---

## 11. 平台实现指导

### 11.1 Windows

- 采集：DXGI DDA 主路径；WGC 回退（窗口/HDR/ACCESS_LOST/混合 GPU）。WGC 注意服务场景限制和合成器节流；`MinUpdateInterval` 按目标帧率设置。
- 编码：NVENC/AMF/QSV 进程内；D3D11 纹理零拷贝；NVENC P1/ULL/CBR/单帧 VBV/无 B 帧；`request_keyframe` 用 SDK API。
- 解码：D3D11VA；NV12/P010 纹理直进 flip swapchain；`VideoProcessorBlt` 做色彩转换。
- 呈现：flip model + waitable + `SetMaximumFrameLatency(1)` + DirectFlip；全屏优先 DirectFlip。
- 光标：本地合成 + `CursorShape` 缓存；高 DPI/多屏 origin 映射。
- 测试：DDA/WGC/RDP 会话/混合 GPU/HDR 四类环境。

### 11.2 Linux

- 采集：X11 SHM + XDamage；Wayland PipeWire DMA-BUF；KMS 仅特权回退。
- 编码：NVENC（CUDA 导入）、VAAPI（DMA-BUF 导入）；QSV/AMF 通过 VAAPI/厂商路径。
- 解码：VAAPI；DMA-BUF 直接进 EGL/Vulkan 纹理；避免 CPU 拷贝。
- 呈现：X11 下 GLX/EGL/Vulkan + `Present`/vsync；Wayland 下 DMA-BUF + 合成器；帧率匹配显示刷新率。
- 节拍：用 `t_cap`（采集前）计算 `next_grab_at`，不是 `grab_done + interval`；固定节拍，不把采集耗时算进帧间隔。
- 测试：X11 双屏、Wayland、NVIDIA DMA-BUF、Intel VAAPI。

### 11.3 PICO / HarmonyOS

- 接入 v2 Caps/MediaCaps；优先硬解 H.264/HEVC；支持 latest-wins/FEC/feedback。
- 移动端可只支持 60fps/1080p、4:2:0；不强制 4:4:4/HDR。
- 补丁层必须支持，否则文字清晰度不达标；若暂不支持，UI 必须标记"兼容模式"。
- 窗口模式：v2 必须支持视口视频（按视口尺寸建编码器/裁剪），不再强制块模式。

### 11.4 Relay

- relay 路径为 `relay envelope(0x10/0x90) | tag(4) | v2 kind | payload`；relay 只看到 0x10/0x90 与 tag，不解析 v2 kind、不重组、不修改载荷。
- 客户端 demux 必须先判断 0x10/0x90 并剥 5B 信封，再按内层 v2 kind 分流；不能把 0x90 当作 v2 扩展 kind 丢弃。
- 长度上限：控制 `5+1+15+1200=1221B`，媒体 `5+1+44+1155=1205B`；低于 IPv4/IPv6 MTU，relay 不再额外分片。
- relay 必须支持 ≥5k pps/20Mbps 的转发；单线程转发需加批处理/缓冲，否则丢包由 FEC/latest-wins 兜底并触发 CC。
- relay 媒体仍为明文；在不可信 relay 上必须提示/禁用，或使用外层加密（不在 v2.0 范围，见 §14）。

---

## 12. 落地顺序（依赖图）

> 这不是"过渡阶段"，而是最终态的实现依赖顺序；每一步都必须按最终接口实现，不做临时协议。

### 12.0 建议文件/模块映射

| 层 | 新增/重写 | 职责 |
|---|---|---|
| `lrc-proto` | `src/media.rs`（新）、`src/caps.rs`（扩展）、`src/message.rs`（新 ID） | MediaCaps/MediaPacket/FEC/Feedback/ClockSync 编解码与边界检查 |
| `lrc-video` | `src/frame.rs`、`src/encoder.rs`、`src/decoder.rs`（新）、`src/nvenc.rs`/`amf.rs`/`vaapi.rs` | GPU 帧抽象、进程内硬编硬解、CPU 回退 |
| `lrc-capture` | `src/wgc.rs`（新）、`src/frame.rs`（新） | DXGI/WGC 统一输出；时间戳/脏区/光标 |
| `lrc-udp` | `src/media.rs`、`src/fec.rs`、`src/feedback.rs`、`src/cc.rs`（新） | 媒体多路复用、FEC、feedback、pacing、CC；可靠控制不变 |
| `lrc-host` | `src/media/{mod,classify,pipeline,patch,sender}.rs`（新） | 分类、状态机、补丁层、发送/CC/统计 |
| `lrc-client` | `src/media/{mod,recv,decode,present,feedback}.rs`（新） | 重组/FEC、硬解、flip 呈现、feedback |
| `lrc-render` | `src/flip.rs`（新）或扩展 `lib.rs` | waitable swapchain、DirectFlip、补丁合成 |
| `lrc-adapt` | 重写策略 | 帧率优先的 ABR/降级顺序 |
| `lrc-panel` | `src/config.rs`/`ui.rs` 扩展 | 60/120、codec 偏好、文本优先、诊断 |
| `lrc-linux` | `src/capture.rs` 扩展、`src/bin/lrc-host-linux.rs` 接入 | X11/PipeWire、VAAPI/NVENC、Linux 客户端呈现 |

### 12.1 协议层（阻塞项）

1. `spec/vectors/` 新增 `media.json`、`caps-v2.json`、`feedback.json`、`fec.json`、`clock.json`。
   - 同时扩展 `spec/vectors/README.md` 与 `lrc-conformance`：支持 `kind: "datagram"`（含 outer kind/多包）与 FEC 恢复场景；更新 `message_name`/`gen`；PICO/Harmony 的向量生成器同步。
2. `crates/lrc-proto`：
   - `PROTO_VERSION=2`、`MediaCaps`、`MediaPacket`、`FecPacket`、`Feedback`、`ClockSync`、`ContentHint`、`KeyframeRequest`；
   - 编解码/边界检查/单测；
   - `spec/PROTOCOL.md`/`CAPABILITIES.md` 增加 v2 指针（不修改 v1 语义）。
3. `lrc-conformance` 校验 decode→re-encode 字节一致；三端 conformance。

> 实现注意：不要把 `PROTO_VERSION` 从 1 直接改成 2 并拒绝 v1。host/client 必须引入 `SUPPORTED_MIN=1`、`SUPPORTED_MAX=2`，按 `ClientHello.version` 选择 v1/v2 路径；`ServerHello.version=min(client, host_max)`。v1 路径的握手/线格式不变。
> 同步点：`lrc-supervisor` 的版本探测、PICO `Proto.kt`、Harmony `Proto.ets`、examples 与测试向量的版本常量。账号模式 HMAC 标签**继续使用 v1 标签**（`LRC/session/v1/host|controller`）并覆盖 version=2 的 transcript；不要改标签，否则 v1 互操作和 `hmac.json` 失效。

**出口**：`cargo test -p lrc-proto`、`cargo run -p lrc-conformance -- verify --dir spec/vectors` 全绿。

### 12.2 编码器/采集抽象

1. `lrc-video`：`GpuFrame`、`VideoEncoder`/`VideoDecoder` 新接口、`EncoderConfig`、`EncodedAu`、`VideoError` 扩展。
2. Windows：NVENC 进程内实现（优先），AMF/QSV 可后置；D3D11 纹理输入。
3. CPU 回退：FFmpeg libavcodec（不是子进程）或 x264；只在无硬件时使用。
4. `lrc-capture`：`CapturedFrame`（GPU 纹理 + dirty + ts）、DXGI 时间戳、WGC 后端。
5. `lrc-linux`：X11/PipeWire 采集与 VAAPI/NVENC 编码。

**出口**：1080p60 编码 ≤10ms p95（GPU），零 CPU 回读；单测/基准。

### 12.3 传输/CC

1. `lrc-udp`：v2 多路复用、MediaPacket/FEC/Feedback 编解码、pacing、latest-wins 队列。
2. `lrc-udp`：CC 状态机、FEC 生成/恢复、帧 deadline。
3. `lrc-transport`：TCP 回退路径（kind|len|payload）；路径降级。
4. `lrc-host`：CC 接入、发送队列、keyframe 请求。
5. `lrc-client`：接收/重组/FEC/feedback。

**出口**：弱网仿真 0/1/5% 丢包、20/50/100ms RTT 下无断流；FEC 恢复率 ≥90%（单丢片/块）。

### 12.4 Host 管线

1. `lrc-host` 新 `media/`：`classify.rs`、`pipeline.rs`、`patch.rs`、`sender.rs`。
2. 状态机/模式切换/补丁层/ROI。
3. 采集→编码→发送线程模型；统计。
4. 去掉主路径 ffmpeg 子进程/重启 IDR；v1 路径保留兼容。

**出口**：1080p60 真实桌面 10min；模式切换 ≤100ms；静止无损；CPU/GPU/内存稳定。

### 12.5 Client 管线

1. `lrc-client` 新 `media/`：`recv.rs`、`decode.rs`、`present.rs`、`feedback.rs`。
2. `lrc-render` flip/waitable/DirectFlip；硬解纹理直显；补丁合成；本地光标。
3. 会话时钟/统计/自适应 jitter。

**出口**：60/120Hz 呈现；p99 帧间隔达标；无累积延迟；长跑稳定。

### 12.6 平台/产品

1. `lrc-panel`：60/120 档、编码偏好、文本优先、诊断页。
2. Windows/Linux 双端验收；PICO/Harmony 接入。
3. 发布说明/升级提示；v1 兼容矩阵。

---

## 13. 测试与验收

### 13.1 测试向量（必须）

| 文件 | 覆盖 |
|---|---|
| `spec/vectors/media.json` | MediaPacket 最小/最大/非法长度、frag 边界、frame_id 回绕、444/HDR flags |
| `spec/vectors/caps-v2.json` | MediaCaps 全字段、未知位、边界值 |
| `spec/vectors/feedback.json` | Feedback 字段、负 delay_gradient、边界 |
| `spec/vectors/fec.json` | FEC 头、块映射、单丢片恢复 |
| `spec/vectors/clock.json` | ClockSync 四时间戳、seq 回绕 |

### 13.2 单元/集成

- 编解码：字节一致、非法输入拒绝、端序。
- 状态机：所有转移、滞回、超时、无黑屏。
- CC：过载/丢包/恢复、滞回、降级顺序。
- FEC：单丢片恢复、双丢片失败、块映射。
- 会话时钟：offset/RTT 计算、异常值过滤。
- 集成：host+client loopback，真实桌面 1080p60 10min。
- 弱网：`tc netem`/udp-proxy 注入 0/1/5% 丢包、20/50/100ms RTT、抖动。
- 浸泡：1h 内存/句柄/丢帧/重连。
- 兼容：v1 client→v2 host、v2 client→v1 host、缺 MediaCaps、未知消息。
- 握手/多路复用：v2 framing 在 AuthResult 后切换；切换后收到 v1 reliable ACK 仍能交给可靠层；relay 路径 `0x10/0x90 + tag + v2 kind`；高半字节 kind 不被当成 v1 消息。
- 补丁：基底匹配/不匹配、ANCHOR keyframe 保持 PATCH、补丁丢失后 feedback frame_id 未确认→重发、锚点后 dirty 清空。

### 13.3 验收指标

| 场景 | 指标 | 门槛 |
|---|---|---|
| LAN 1080p60 | click-to-photon p95 | ≤50ms |
| LAN 1080p60 | 帧间隔 p99 / jank | ≤1.5×16.7ms / <1%；freeze（不含主动恢复窗口）0 次/10min，恢复 ≤500ms |
| LAN 1080p60 | 模式切换 / 首帧 | ≤100ms / ≤200ms |
| WAN 30ms RTT、1% 丢包 | p95 e2e / fps / freeze | ≤100ms / ≥55fps / 0 次 >200ms |
| WAN 100ms RTT、5% 丢包 | fps / 恢复 / 重连 | ≥30fps / ≤500ms / 0 次 |
| 静止文字 | 补丁追平 / 像素一致 | ≤500ms / 逐块一致 |
| 120Hz 客户端 | 呈现帧率 / jank | 120fps 或稳定 60fps / <1% |
| 长跑 1h | 内存/句柄/解码错误 | 无增长趋势 / 0 崩溃 |

### 13.4 DoD

- [ ] RFC 0002 通过，spec/PROTOCOL/CAPABILITIES 更新（v2 指针）
- [ ] spec/vectors 五组新增，conformance 三端全绿
- [ ] lrc-proto v2 类型/编解码/单测
- [ ] host/client 参考实现（Windows + Linux）
- [ ] PICO/Harmony 至少一端互操作，另一端排期
- [ ] 弱网/长跑/真机验收报告
- [ ] 发布说明/回滚方案/兼容矩阵

---

## 14. 风险与开放问题

| 风险 | 影响 | 缓解 |
|---|---|---|
| 硬件编码 SDK 接入成本（NVENC/AMF/QSV/VAAPI） | 进度/平台差异 | 先 NVENC；AMF/QSV 复用 FFmpeg libavcodec；接口抽象隔离 |
| WGC 60fps/服务限制、DDA RDP 不可用 | 采集不可用/降帧 | DDA 主路径 + WGC 回退；检测会话类型；明确限制 |
| XOR FEC 每块只能恢复 1 片 | 突发丢包恢复不足 | 分块交织 + 关键帧更高 FEC + NACK；后续可换 RS |
| relay 单线程 pps 上限 | 高码率/高帧率丢包 | relay 批处理/缓冲；CC 降档；容量验收 |
| 4:4:4/10-bit/HDR 客户端解码覆盖 | 清晰度档不可用 | caps 门控；默认 4:2:0 + 补丁无损 |
| 会话时钟误差 | e2e 统计偏差 | 四时间戳 + 最小 RTT 样本 + EWMA；异常过滤；未校准标 unknown |
| 媒体明文经不可信 relay | 隐私/安全 | 文档/UI 提示；后续外层加密（v2.1） |
| 移动端性能/硬解差异 | 60fps 不达标 | 移动端 1080p60/4:2:0；补丁层必须；UI 标记降级 |
| 双模状态机复杂 | 切换卡顿/回归 | 状态表单测 + 真机过渡帧检查；最短停留/滞回 |
| v1/v2 双路径维护 | 代码分叉 | v1 冻结，只修安全；新功能只进 v2 |

**开放问题（落地前必须定）**：
1. 编码器 API：直接 NVENC SDK，还是 FFmpeg libavcodec + 硬件帧？建议直接 SDK 做 Windows NVENC，其余用 libavcodec。
2. FEC 参数与 CC 的耦合：FEC 开销是否固定计入 target，还是单独预算？本文按"计入"。
3. 补丁层与视频层的合成：客户端用独立补丁纹理还是直接 update 基底？建议独立纹理 + 最后合成，避免读写冲突。
4. 4:4:4 的码率/解码策略：仅文本模式按需开，还是全程可选？建议按需 + caps 门控。
5. relay 加密是否进入 v2.0：本文列为 v2.1；若对外发布，必须提前。

---

## 附录 A：字节布局速查

```
MediaCaps (0x0A) = 24B payload（线上 25B，含消息类型）
  0 u32 features_ext
  4 u16 codec_mask_ext
  6 u16 max_width
  8 u16 max_height
 10 u8  max_refresh_hz
 11 u8  flags
 12 u32 max_bitrate_kbps
 16 u32 min_bitrate_kbps
 20 u16 fec_max_pct
 22 u16 max_fps

MediaPacket = 44B + payload
  0 u8 kind (0x81/0x82); 1 u8 flags; 2 u32 media_id; 6 u32 frame_id;
 10 u32 base_frame_id; 14 u16 frag_index; 16 u16 frag_count;
 18 u32 frame_bytes; 22 u64 capture_ts_us; 30 u64 send_ts_us;
 38 u16 payload_len; 40 u16 fec_m; 42 u16 reserved

FEC = 32B + payload
  0 u8 kind (0x83); 1 u8 media_kind (0x81/0x82); 2 u8 flags; 3 u8 reserved;
  4 u32 media_id; 8 u32 frame_id; 12 u16 block_start;
 14 u16 block_count; 16 u16 parity_index; 18 u16 fec_m;
 20 u64 send_ts_us; 28 u16 payload_len; 30 u16 reserved

Feedback = 50B
  0 u8 kind (0x84); 1 u8 flags; 2 u32 feedback_seq; 6 u32 media_id;
 10 u32 frame_id; 14 u32 highest_seen; 18 u64 recv_bytes;
 26 u32 recv_bitrate_bps; 30 i32 delay_gradient_us;
 34 u16 loss_permille; 36 u16 fec_recovered; 38 u16 decode_ms;
 40 u16 present_ms; 42 u16 display_hz; 44 u16 target_fps;
 46 u16 fec_observed_pct; 48 u16 late_drop

ClockSync = 38B payload（线上 39B，含消息类型）
  0 u8 kind; 1 u8 reserved; 2 u32 seq;
  6 u64 t0_us; 14 u64 t1_us; 22 u64 t2_us; 30 u64 t3_us
```

## 附录 B：状态转移速查

```
INIT -> VIDEO           首个普通 keyframe 就绪
INIT -> v1 fallback     无视频/块编码或编码器不可用（关闭后 version=1 重连）
VIDEO -> REFINE         motion <= 0.10 连续 250ms 且 dwell >= 1s
REFINE -> PATCH         脏 tile 追平
REFINE -> VIDEO_PENDING motion >= 0.45 连续 3 帧且 dwell >= 1s
PATCH -> VIDEO_PENDING  motion >= 0.45 连续 3 帧且 dwell >= 1s
VIDEO_PENDING -> VIDEO  keyframe AU 编码完成
any -> RECOVER          keyframe 丢失/解码失败/feedback keyframe_missing
RECOVER -> PATCH        ANCHOR keyframe 解码成功
RECOVER -> VIDEO        普通 keyframe 解码成功
any -> DEGRADED         CC 低于当前档位下限
DEGRADED -> VIDEO/PATCH 2 个 feedback 周期无过载且码率恢复
any -> STOPPED          会话结束
```

## 附录 C：默认常量

| 常量 | 值 |
|---|---|
| `ENTER_VIDEO_RATIO` | 0.45 |
| `ENTER_VIDEO_FRAMES` | 3 |
| `EXIT_VIDEO_RATIO` | 0.10 |
| `EXIT_VIDEO_MS` | 250ms（帧数按 fps 换算，60fps≈15） |
| `MIN_MODE_DWELL` | 1000ms |
| `KEYFRAME_INTERVAL` | 2000ms |
| `KEYFRAME_MIN_GAP` | 200ms |
| `KEYFRAME_TIMEOUT` | 500ms |
| `FEEDBACK_INTERVAL` | 50ms |
| `FRAME_DEADLINE` | max(2×frame_interval, 40ms) |
| `MAX_MEDIA_FRAME` | 8MiB（8,388,608B） |
| `MAX_MEDIA_FRAGS` | 8192 |
| `MEDIA_PAYLOAD_MAX` | 1155B |
| `MAX_FEC_BLOCKS` | 256 |
| `DEFAULT_FEC_PCT` | 10 |
| `DEFAULT_TARGET_BPS` | 4Mbps |
| `MIN_FPS` | 30 |


## 15. 实现状态（2026-12-11）

- Rust Windows host/client 已默认 v2 会话：两阶段握手、MediaCaps/ContentHint、MediaPacket/FEC/补丁/feedback/ClockSync；TCP 与 UDP direct e2e 已出画面并通过补丁闭环验证（见 RELEASES.md）。
- Linux host（`lrc-host-linux`）已接入 v2 并作为 yanfa2 生产被控端：managed 会话、X11 采集、补丁/ANCHOR、feedback/CC、ClockSync、dirty_pending 重发、补丁/ANCHOR pacing；运行时切显示输出/采集尺寸变化会重建编码器并重发 ANCHOR + `CaptureRect`，会话不断（LRC-008 显示源切换已修复，窗口模式 v2 仍待接）。Linux 控制端 `lrc-client-linux` 已接 v2（LRC-006 已修复）。
- v1 兼容：host 同时接受 1/2；客户端 v2 优先，仅在「对端明确不支持 v2」或「v2 媒体初始化失败」时对本次连接降级 v1 一次；ServerHello 超时/IO 属瞬时错误，继续 v2 重试；认证阶段 5s；重连重新协商（LRC-001）。examples 固定 v1，v2 窗口模式暂降级 v1。
- 媒体闭环：Windows 与 Linux host 均实现 dirty_pending（自基底未确认 tile 每 100ms 重发完整快照，feedback 确认后清除）、ANCHOR 未确认重发、PATCH 态 FEC 自适应（10% 起步、丢包升高、无丢包回落）与补丁/ANCHOR pacing（8–20Mbps）；客户端补丁 deadline 计入 pacing 传输预算。
- Linux 端 CC（LRC-010）：VIDEO 态 `target_bps` 落地为编码器码率（<20% 且 <2s 去抖，重启后首帧 IDR），`step` 仍只记录、不调分辨率；PATCH 态 FEC 独立自适应。
- 构建可追溯（LRC-011）：host 启动日志打印 git commit/构建时间，`scripts/deploy-yanfa2.sh` + `~/lrc-build` git 工作树记录 commit/sha256；Linux `cargo check --workspace`、Windows `cargo check --workspace --all-targets` 均通过（LRC-004/005，CI 已加门槛）。
- 临时取舍：host 仍用 ffmpeg 子进程 H.264 编码（§12.2 进程内硬编未接）；client 为适配其 200ms+ 延迟暂用“本地首片到达 deadline + 关键帧 500ms 宽限”，latest-wins 与 e2e 统计不变。
- 未完成：§12.2（NVENC/AMF/QSV/VAAPI、DXGI/WGC/PipeWire、flip/waitable 呈现）、v2 窗口模式、Linux 分辨率阶梯（`step`）、PICO/Harmony 互操作、真机弱网/长跑验收。

---

*规范：DSH（lead），2026-12-10；实现状态更新 2026-12-11。目标态 v2；Rust Windows host/client、Linux host 与 Linux 控制端已默认 v2，PICO/Harmony 仍 v1。落地按 §12 顺序执行，DoD 见 §13.4。*
