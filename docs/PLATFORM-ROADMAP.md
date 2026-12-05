# lrc 长期开发规划（2026-12 起）

> 定位：**自用、单人多设备远控**。不是多租户 SaaS，不做企业后台/计费/合规套件。
> 目标：一个账号，在自己的 Windows/Linux 电脑、PICO、HarmonyOS 手机之间，稳定地看屏、听声、操作。
> 视角：24 个月；按 1 名主力开发 + AI 辅助估算，时间是量级而非承诺。

## 0. 愿景与边界

### 0.1 北极星

**任何网络下，一键连上自己的设备；画面能看、声音能听、输入能用；断线能自己回来。**

### 0.2 产品边界

做：

- Windows 被控端（主）、Linux X11 被控端（次）
- Windows/Linux 主控端
- PICO 主控端（VR 看桌面）
- HarmonyOS 主控端 + **投屏/协助**被控端（只观看，不做全量输入注入）
- 账号/设备目录、直连/中继、块模式 + H.264 视频 + Opus 音频
- 窗口模式、多显示器、键盘/鼠标/触摸、断线重连

不做（至少 24 个月内）：

- 多租户、团队管理、计费、审计报表
- 企业 MDM、批量部署、策略中心
- 4K60 多路并发、SFU、SVC、云桌面
- macOS 客户端（如需要另立项目，不混入当前路线）
- 完整无人值守的 HarmonyOS 被控（系统权限不允许，定位为投屏/协助）

### 0.3 指导原则

1. **先可用，再强大**：连接成功率、稳定性优先于新功能。
2. **协议先收口**：任何跨端功能先改 spec/lrc-proto，再改客户端。
3. **契约共享 > 代码共享**：三端共享字节契约和测试向量，不强行共享热路径代码。
4. **平台角色不同**：Windows 是主被控；Linux 次之；Harmony 只做投屏/协助；PICO 只做主控。
5. **自用也要安全**：目录 TLS、HMAC、token 不落日志；媒体加密按“是否外部分享”决策。
6. **单人可持续**：每个阶段只开 2–3 条主线，避免同时铺开三端大功能。

## 1. 当前基线（2026-12-05，Phase 0 收口后）

- 单仓已完成：crates/ + apps/pico + apps/harmony + spec/ + docs/。
- 协议：v1；0x08/0x09 caps 与 0x33–0x36 窗口消息已进 lrc-proto，单测通过。
- Rust：Windows 被控/主控/面板/relay/目录/视频/音频最完整；**Windows 窗口 host C1–C7（W-A）已实现**；
  host/client 已接能力协商（老客户端 legacy 兼容）。
- PICO：主控端，账号+relay+窗口 C1–C5 真机验证；**H.264 硬解视频通道已跑通（2026-12-05，1080p ~30fps）**；音频未做。
- HarmonyOS：主控 + 投屏/协助；窗口客户端 + caps 已接；账号未真实验证；视频/音频未做。
- 工程：**CI（Rust Win/Ubuntu、PICO、向量同步、Harmony self-hosted）与 conformance 已落地**；
  **0.2.0-rc 打包脚本与发布说明已落地**（PICO/Harmony 产物依赖本机工具链）。

## 2. 平台角色矩阵

| 平台 | 主控 | 被控 | 视频 | 音频 | 窗口 | 输入 |
|---|---|---|---|---|---|---|
| Windows | 是 | 是（主） | H.264/HEVC | Opus | host 待做 | 完整 |
| Linux X11 | 是 | 是（次） | 实验 | 实验 | 不做 | XTEST + IME |
| PICO | 是 | 否 | 待做 H.264 | 待做 Opus | 客户端已有 | 触摸/手柄 |
| HarmonyOS | 是 | 投屏/协助 | 待做 H.264 | 待做 Opus | 客户端已有 | 仅观看/协助 |

> HarmonyOS 被控的“仅观看”由 HostCaps 的 VIEW_ONLY 表达；客户端不显示键鼠入口。

## 3. 路线图总览

| 阶段 | 时间 | 主题 | 关键结果 |
|---|---|---|---|
| Phase 0 | 2026-12（2 周） | 地基收口 | caps 接入、窗口 host、CI、conformance 骨架 |
| Phase 1 | 2027-01–03 | 可用 | PICO 视频/音频、Harmony 投屏、窗口联调、重连 |
| Phase 2 | 2027-04–06 | 好用 | Harmony 视频/音频、多屏、输入完整、性能 |
| Phase 3 | 2027-07–12 | 稳定 | 安全、观测、Linux Wayland、打包/升级、共享核评估 |
| Phase 4 | 2028 | 扩展（可选） | 多窗口、远程应用、协作标注、产品化决策 |

## 4. 阶段详情

### Phase 0：地基收口（2 周）

目标：让三端“按同一份契约开发”，并把窗口模式真正跑通。

交付：

1. Rust host/client 接入 ClientCaps/HostCaps：老客户端默认块模式/无音视频；移动端不再需要 --video off。
2. Rust host 实现窗口 C1–C7（W-A 裁剪式）：WindowList/SelectWindow/CaptureRect/FrameRate + 输入 origin。
3. PICO/Harmony 接真实 host 窗口联调；至少一端真机通过。
4. CI：Rust Windows/Ubuntu；PICO JDK17；Harmony nightly/self-hosted。
5. conformance：三端读取同一组 spec/vectors；先覆盖 caps + 窗口 + HMAC。
6. 发布：desktop/pico/harmony 各一个 0.2.0-rc，带协议版本/校验和。

验收：

- 老客户端连新 host：只块模式，不崩。
- 新 PICO/Harmony 连新 host：窗口列表→选择→全帧→输入 origin 正确。
- 三端 conformance 全绿。
- 主分支无未提交 WIP。

风险：窗口枚举/裁剪的 Windows 细节（DPI、最小化、跨屏、UWP）可能超 2 周；先做 W-A，不碰 W-B。

#### Phase 0 实施状态（2026-12-05）

| 交付 | 状态 | 证据 |
|---|---|---|
| 1. Rust host/client 接 caps | ✅ Windows | lrc-proto caps 语义（legacy/交集/VIEW_ONLY）、lrc-host 300ms 收 ClientCaps + HostCaps 回包 + 媒体/窗口门控、lrc-client 发 caps/收 HostCaps/VIEW_ONLY 丢弃输入 |
| 2. Rust host 窗口 C1–C7（W-A） | ✅ Windows | crates/lrc-host/src/window.rs（枚举/稳定 id/节流/视口状态机）+ session 集成；GDI 补 FULL 保证 C2；窗口模式仅块模式 |
| 3. PICO/Harmony 真实 host 窗口联调 | 🟡 Harmony ✅ / PICO ✅（C1–C5） | Harmony：C1–C5 + 输入 origin + direct_udp；PICO：C1–C5 真机通过 + W4 211–226ms（§6.2）；剩 W3 60fps（受 host caps 30 限制）与 W6/A6 |
| 4. CI Rust Win/Ubuntu + PICO + Harmony | ✅ 配置完成 | .github/workflows/ci.yml + harmony-nightly.yml；Harmony 走 self-hosted（本机无工具链） |
| 5. conformance（caps + 窗口 + HMAC） | ✅ | spec/vectors 33 条 + crates/lrc-conformance + PICO 单测读文件 + Harmony 生成常量；三端同源 |
| 6. 0.2.0-rc 发布（三端） | 🟡 部分 | scripts/release.ps1 + RELEASES.md；desktop 产物本机可出，PICO/Harmony 依赖本机工具链（缺失则 SKIP） |

验收对照：

- 老客户端连新 host：只块模式、不崩 → ✅（window-probe --legacy 5 项 + Rust 单测）。
- 新 PICO/Harmony 连新 host：窗口列表→选择→全帧→输入 origin → ✅ Harmony 真机（Mate 70 Pro+）已验证；
  PICO 真机待把设备接入 adb 后按同一脚本复验。
- **Harmony 被控（投屏/协助）账号模式已实现并真机验证（2026-12-05，原 Phase 1 主线 B 提前完成）**：
  心跳 allow/ready 上线 → 控制端 allocate → 被控端快照发现 pending → /v1/incoming 领 grant(secret)
  → 受管握手 → /v1/active → 收 ClientCaps 回 HostCaps(VIEW_ONLY) → 断开 /v1/end 释放；
  Windows 主控端可观看 Harmony 屏幕（只观看，不做输入注入）。
- 三端 conformance 全绿 → ✅ Rust + PICO 本机执行；Harmony 依赖 self-hosted CI。
- 主分支无未提交 WIP → 发布前保持干净（0.2.0-rc.1 提交）。

已知偏差与后续：

- Linux 被控端（lrc-host-linux）尚未接 caps/窗口：Phase 0 只要求 Windows 被控端（风险表也指出 Windows 细节优先），Linux 排 Phase 1 主线 C。
- 桌面主控端未实现窗口选择 UI，因此不声明 WINDOW_MODE（契约允许）；PICO/Harmony 是窗口模式的主客户端。
- Windows 窗口细节（UWP/跨屏/DPI）按 W-A 语义交付：被遮挡时看到遮挡内容、跨屏窗口标记不可选。

### Phase 1：可用（2027-01–03，10–12 周）

目标：自己日常愿意用；PICO 能看视频/听声音；Harmony 能稳定投屏。

主线 A：PICO 视频/音频（优先）

- H.264 硬解 ✅ 2026-12-05 首版：MediaCodec（`c2.qti.avc.decoder`）**无 Surface + CPU YUV 转换**（PICO 6.3 Surface/ImageReader 会崩）；
  1080p 约 30fps、4Mbps；YUV→ARGB 4 线程 20ms/帧。Surface/GLES 渲染与内存复用后续优化。
- Opus → AudioTrack ⏸ 2026-12-05 暂停：Ogg 拆包/OpusHead/解码器启动已通，但 PICO `c2`/`OMX` 均无 PCM 输出；
  代码保留，待 NDK libopus 再接回（客户端暂不声明 AUDIO_OPUS）。
- 块模式/视频模式互切；窗口模式先保持块模式。
- 自适应码率、关键帧请求、30 分钟稳定性。
- 验收：真实 Rust host，1080p，音画同步，CPU/发热可接受。

主线 B：Harmony 投屏/协助

- ~~稳定 screenshot/AVScreenCapture 采集；VIEW_ONLY 能力位~~ ✅ 2026-12-05：账号模式被控 + HostCaps VIEW_ONLY 真机验证；
  采集已改用原生 **AVScreenCapture 原始 RGBA 流**（screenshot 仅回退），连续截图白罩问题解决；动态帧率/延迟与 H.264 硬编待后续。
- PC/PICO 观看 Harmony 屏幕；不做全量注入。
- 验收：8–15fps 稳定；前台常驻；不承诺操作其他应用。

主线 C：窗口 host + 账号/重连

- Windows host 窗口 C1–C7 完整；PICO/Harmony 联调。
- 账号跨端：Windows/PICO/Harmony 登录→设备列表→allocate→连接→active/disconnected（Harmony 被控侧 active/end 已接通并真机验证；PICO 被控不做）。
- 断线自动重连、会话恢复 30s。
- 验收：三端账号流程跑通；窗口切换 ≤300ms（真机口径）。

Phase 1 总验收：

- 日常办公/看视频/看手机投屏三条路径可用。
- 连接成功率 ≥95%（含 relay 兜底）。
- 首帧 LAN <2s、公网 <5s。
- 崩溃/卡死可恢复，不需要重启 App。

### Phase 2：好用（2027-04–06，10–14 周）

- Harmony 视频/音频：AVCodec H.264 + Opus；与 VIEW_ONLY 组合。
- 多显示器：移动端 UI 接入 DisplayList/SelectDisplay；桌面端完善切换。
- 输入完整：PICO 手柄/键盘/滚轮/右键；Windows 键盘/IME；Harmony 仅观看。
- 性能：PICO 渲染延迟、Harmony 采集帧率、Rust host CPU/带宽。
- 体验：设备列表状态、重连提示、错误文案、首次使用引导。
- 验收：PICO/Harmony 都能 1080p 稳定；窗口/多屏/输入无明显回归。

### Phase 3：稳定（2027-07–12，12–16 周）

- 安全：媒体加密（如开始外部分享）、token 存储、签名/分发、依赖审计。
- 观测：会话日志、stats、崩溃/卡顿记录；不采集隐私内容。
- Linux：Wayland 评估（X11 保持）、IME/物理键完善、打包。
- 工程：共享 Rust core 评估（只限 proto/auth/directory 纯函数）；CI 缓存/测试时长优化。
- 发布：自动更新/安装器；版本矩阵；回滚方案。
- 验收：连续 7 天日常使用无阻断；恢复/排障有日志；发布可复现。

### Phase 4：扩展（2028，可选）

只有在 Phase 1–3 稳定且自己确实需要时才做：

- 多窗口并流/窗口级采集（W-B）
- 远程应用/远程摄像头
- 协作标注/第二控制端
- 产品化/对外分享（需重新评估安全、合规、成本）

## 5. 里程碑与验收

| 里程碑 | 内容 | 验收 |
|---|---|---|
| M0 | 单仓 + spec + caps 协议层 | 已完成：cargo test、spec/、vectors 骨架 |
| M1 | caps 接入 + 窗口 host | 老客户端兼容；PICO/Harmony 真机窗口通过 |
| M2 | PICO 视频/音频 | 1080p H.264 + Opus，30 分钟稳定 |
| M3 | Harmony 投屏/协助 | VIEW_ONLY；8–15fps；PC/PICO 可看 |
| M4 | 三端账号/重连 | 登录→连接→恢复全链路 |
| M5 | Harmony 视频/音频 + 多屏/输入 | 两端日常可用 |
| M6 | 稳定/安全/发布 | 7 天无阻断；可复现发布 |
| M7 | 共享核评估/扩展 | 有数据支撑的取舍 |

## 6. 工作流与依赖

### 6.1 工作流

1. 协议/传输（Rust core）
2. 桌面端（Windows/Linux host/client/panel）
3. PICO
4. HarmonyOS
5. 媒体（视频/音频）
6. 基础设施（CI/发布/观测）

### 6.2 依赖顺序

- 窗口 host 是 PICO/Harmony 窗口真实联调的前置。
- caps 接入是去掉 --video off、启用移动视频/音频的前置。
- PICO 视频先于 Harmony 视频（收益/风险比更高）。
- 共享 Rust core 必须等 conformance 稳定后再评估。

### 6.3 单人节奏

- 每阶段只开 2–3 条主线。
- 每周一个可验收的小切片；不追求三端同时推进。
- 大功能先做“host + 一个客户端 + 契约测试”，另一个客户端后补。

## 7. 指标

| 指标 | 目标 |
|---|---|
| 连接成功率 | ≥95%（含 relay 兜底） |
| 首帧 | LAN <2s；公网 <5s |
| 输入 RTT | LAN <80ms；公网 <150ms |
| 1080p 帧率 | 桌面 30fps；PICO/Harmony 稳定 20fps+ |
| 静止带宽 | 0 B/s（块模式） |
| 崩溃/卡死 | 7 天日常使用 0 次阻断 |
| 协议漂移 | conformance 100% |
| 回归测试 | 单测 <5 分钟；全量 <15 分钟 |
| 发布 | 可复现、带 tag/校验和 |

## 8. 风险与缓解

| 风险 | 影响 | 缓解 |
|---|---|---|
| 单人时间/精力 | 路线延期 | 每阶段 2–3 主线；砍非核心；AI 辅助测试/文档 |
| Harmony 权限/后台 | 投屏不稳定 | 定位 VIEW_ONLY；前台常驻；不做全量注入 |
| 移动解码器差异 | 视频/音频跑不起来 | 先 H.264/Opus；spike 平台解码器；保留块模式 |
| relay 带宽/明文 | 成本/隐私 | 自用可信 VPS；需要外部分享时再加密 |
| Windows 窗口/DPI/UAC | 窗口模式复杂 | 先 W-A 裁剪；跨屏禁选；UAC 挂起恢复 |
| Linux Wayland | X11 方案失效 | 明确 X11 优先；Wayland 另立里程碑 |
| 协议漂移 | 三端互不兼容 | spec + vectors + conformance + caps |
| 测试 flaky | CI 不可信 | 时序测试串行/确定性代理；nightly 设备测试 |
| 仓库体积 | clone/push 慢 | 大截图/LFS/Release 附件；构建产物不入库 |

## 9. 决策门

- G1（Phase 1 结束）：PICO 视频是否达到日常可用？决定 Harmony 视频排期。
- G2（Phase 2 结束）：是否外部分享/发布？决定媒体加密、签名、合规。
- G3（Phase 3 中）：是否把 proto/auth/directory 抽成共享 Rust core？看漂移 bug 数和维护成本。
- G4（12 个月）：继续产品化还是冻结为自用工具？避免无边界扩张。

## 10. 发布节奏

- 协议版本：protocol-v1.x（能力追加不升大版本；破坏性变更升 v2）。
- 应用版本：desktop-v0.x、pico-v0.x、harmony-v0.x。
- 每个 release 附 RELEASES.md：应用版本/协议版本/支持特性/core commit。
- 主分支始终可构建；tag 只在验证通过后打。
- 构建产物走 GitHub Releases，仓库不提交 dist/APK/HAP。

## 11. 明确不做

- 多租户/企业控制台/计费
- 全平台功能对等（Harmony 只投屏/协助）
- 三端同时大重构
- 为了“共享代码”重写移动端热路径
- 没有验收数据的“大功能”合并

## 12. 30 / 60 / 90 天

### 30 天

- caps 接入 Rust host/client；老客户端兼容。
- 窗口 host C1–C7；PICO/Harmony 至少一端真机窗口通过。
- CI + conformance 骨架。

### 60 天

- PICO H.264 + Opus 跑通真实 host。
- Harmony VIEW_ONLY 投屏稳定。
- 三端账号/重连联调。

### 90 天

- PICO 视频/音频日常可用；Harmony 投屏可用。
- 发布 0.2.0（三端）。
- 根据数据决定 Harmony 视频排期。
