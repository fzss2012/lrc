# RFC 0002: 实时媒体管线 v2（控制/媒体分离 + 双模编码）

- 状态：Draft（Rust Windows host/client 已默认 v2 会话；Linux/PICO/Harmony 仍 v1）
- 日期：2026-12-10
- 作者：DSH（lead）
- 目标协议版本：v2（`PROTO_VERSION = 2`）
- 影响端：Rust Windows/Linux、PICO、HarmonyOS

## 1. 摘要

把当前"块差分 + 可选整帧视频"的单路径，升级为 **控制与媒体分离、运动/静止双模** 的实时媒体管线：运动画面走进程内硬件 H.264/HEVC/AV1，静止文字走块级无损补丁；媒体走不可靠数据报 + FEC + 最新帧覆盖 + 延迟梯度拥塞控制。目标 1080p60 稳定、LAN p95 ≤50ms、静止像素级无损。

完整规范见 [spec/REALTIME-MEDIA.md](../REALTIME-MEDIA.md)。

## 2. 动机

- 现场审查（[docs/FRAMERATE-REVIEW.md](../../docs/FRAMERATE-REVIEW.md)）：yanfa2 在 `--fps 60 --video-max-fps 60` 下 video 模式仅 18.2fps；Windows 全屏块编码 510 块约 174ms/帧（5.7fps）。
- 行业调研（[docs/REMOTE-DESKTOP-TECH-SURVEY.md](../../docs/REMOTE-DESKTOP-TECH-SURVEY.md)）：30→60fps 可把端到端延迟降低约 45%；头部产品采用"运动视频 + 静止无损"（Citrix Build-to-Lossless、RDP mixed-mode、PCoIP Auto Offload）。
- 现有 v1 的 1s `FrameAck`、8MB 应用层窗口、可靠 UDP 统一承载媒体，会带来秒级闸门与队头阻塞；视频 IDR 靠重启 ffmpeg，切换有 300ms 级停顿。

## 3. 线格式

- 新消息：`MediaCaps(0x0A)`、`KeyframeRequest(0x19)`、`ClockSync(0x38)`、`ContentHint(0x39)`、`MediaControl(0x3A)`。
- 新媒体包：`MediaPacket`（44B 头）、`FecPacket`（32B 头）、`MediaFeedback`（50B）；均小端。
- UDP 首字节 `kind` 多路复用（独立命名空间）：`0x80 CONTROL`（v1 可靠 UDP 包）、`0x81/0x82` 媒体、`0x83` FEC、`0x84` feedback；`0x01..0x7F` 保留给 v1 可靠层，v2 媒体永不解析为 v1 消息。
- `media_id` = `ServerHello.nonce_s[0..4]` 小端 u32（0→1），贯穿 MediaPacket/FEC/Feedback；不是 lrc-udp 的 `conn_id`。
- `MediaCaps` 固定 24B；扩展 features/codec 位见规范 §5.2。
- 媒体包上限：单帧 8MiB、分片 ≤8192、载荷 ≤1155B；FEC XOR，块映射 `i mod m`。
- 补丁层：补丁 `base_frame_id` 必须非 0 且等于当前基底视频帧；host 重发**未被 feedback 确认**的脏 tile，`feedback.frame_id` 确认后移除；仅当未确认脏集非空且满足 2s/50%/8MiB 条件时发 `ANCHOR` keyframe，`ANCHOR` 需确认后才切基底/清脏集。
- 与现有消息关系：`VideoFrame/VideoAu/VideoAck` 仅 v1；v2 不使用。

## 4. 兼容性

- **两阶段握手**：`ClientHello`→`AuthResult` 一律 v1 framing；`ServerHello.version=2` + `AuthResult(ok)` 后切 v2 framing。
- v2 客户端先以 version=2 发起；v1 host 回 `AuthResult(reason=2)` 后，客户端关闭并用 version=1 重试一次。v2 host 同时接受 1/2；v1 客户端行为不变。
- v2 会话缺少任一方 `MediaCaps` → 关闭并以 version=1 重连一次；v2 会话内不得回退到 `VideoFrame/VideoAu`。
- 缺少 `MEDIA_DATAGRAM/LATEST_WINS/FRAME_FEEDBACK/PATCH_LAYER` 任一能力位 → 不启动 v2 媒体，按 v1 重连。
- 还必须至少有一种视频编码（H.264/HEVC/AV1）和一种块编码（LOSSLESS/JPEG/RAW）；否则按 v1 重连。
- 破坏性变更：升 `PROTO_VERSION=2`；v1 线格式不变。
- 未知 kind/消息/扩展位丢弃或忽略，不断连。
- 控制通道仍用 v1 可靠 UDP；媒体包不进入可靠窗口。

## 5. 测试向量

- 新增 `spec/vectors/media.json`、`caps-v2.json`、`feedback.json`、`fec.json`、`clock.json`；扩展 `spec/vectors/README.md` 与 `lrc-conformance` 支持 `kind: "datagram"`、多包 FEC 恢复场景。
- 覆盖：最小/最大/非法长度、frag 边界、frame_id 回绕、负 delay gradient、FEC 单丢片恢复、未知位、`KeyframeRequest/ContentHint/MediaControl`。
- 三端 conformance：Rust `lrc-conformance` + PICO + Harmony 读同一组 JSON。

## 6. 实现计划

1. `lrc-proto`：v2 类型/编解码/单测；`spec/PROTOCOL.md`/`CAPABILITIES.md` 增加 v2 指针。
2. `lrc-video`：`GpuFrame`、进程内硬件编码接口/实现（Windows NVENC 优先）。
3. `lrc-capture`：DXGI 时间戳 + WGC；`lrc-linux`：X11/PipeWire + VAAPI/NVENC。
4. `lrc-udp`/`lrc-transport`：媒体多路复用、FEC、feedback、pacing、CC；TCP 回退。
5. `lrc-host`：分类器/状态机/补丁层/发送/CC/统计。
6. `lrc-client`：重组/FEC/硬解/latest-wins/flip/feedback。
7. `lrc-panel`：60/120 档、codec 偏好、文本优先、诊断页。
8. PICO/Harmony：MediaCaps + 媒体数据报 + 硬解；窗口模式支持视频。

> 版本/标签：host/client 引入 `SUPPORTED_MIN=1/SUPPORTED_MAX=2`；`lrc-supervisor`、PICO `Proto.kt`、Harmony `Proto.ets` 同步；账号模式 HMAC 标签继续用 v1 标签并覆盖 version=2 transcript。

## 7. 风险与回滚

- 风险：硬件编码 SDK 接入成本；WGC/DDA 平台限制；XOR FEC 单块单丢片；relay pps；4:4:4/HDR 解码覆盖；媒体明文经不可信 relay。
- 回滚：`PROTO_VERSION=1` 走 v1；v2 功能用 `MediaCaps` 门控，可按会话关闭；不修改 v1 线格式。
- 兼容窗口：v1 冻结维护；v2 新功能不回移。

## 9. 实现进度（2026-12-10 起，2026-12-11 更新）

- 已完成：lrc-proto v2 线格式与边界检查（MediaCaps/MediaPacket/FecPacket/MediaFeedback/ClockSync/KeyframeRequest/ContentHint/MediaControl、FEC 参数与 XOR 恢复、补丁 blob、frame_id 回绕、datagram/relay demux）；消息 ID 0x0A/0x19/0x38/0x39/0x3A 已进 Message 枚举。
- 已完成：spec/vectors 的 media/caps-v2/feedback/fec/clock 五组向量与 lrc-conformance 的 datagram/FEC 恢复校验（decode→re-encode 字节一致、非法包拒绝）。
- 已完成：lrc-udp 传输纯逻辑（首字节 demux + relay 信封、pacing 令牌桶、§8.2 CC 状态机、feedback 去重）；lrc-host / lrc-client 的 media 纯逻辑模块（分类器/状态机/补丁/发送；重组/FEC/latest-wins/会话时钟/feedback）。
- 已完成（2026-12-11）：Windows host/client 会话接入并默认 v2——两阶段握手、MediaCaps/ContentHint、MediaPacket/FEC/补丁/feedback/ClockSync、TCP 与 UDP direct e2e 出画面；v1 兼容（host 接受 1/2，客户端仅在对端明确拒绝 v2 或媒体初始化失败时对该次连接降级一次，瞬时错误继续 v2 重试）。Linux host 也已接入 v2。
- 未完成：NVENC/AMF/QSV/VAAPI 进程内编解码、DXGI/WGC/PipeWire 采集、flip/waitable 呈现、v2 窗口模式、PICO/Harmony 互操作与真机验收。Linux 控制端仍固定 v1（Linux host 已接 v2）。
- 下一步：硬件编码/采集接入 → 窗口模式与动态分辨率 → 平台/移动端互操作 → 弱网/长跑验收。

## 8. 备选方案

- 只升 v1 加字段：无法解决可靠媒体队头阻塞/1s ack，否决。
- 全量 WebRTC：对自托管桌面客户端收益低于改自研 UDP，且默认缓冲/CC 需重调，否决。
- 继续块 JPEG 承载运动：现场 5.7fps，否决。
- AV1 SCC/8K 优先：与"流畅度第一"冲突，否决。
