# lrc 发布记录

> 发布规则见 docs/PLATFORM-ROADMAP.md §10：协议版本 protocol-v1.x（能力追加不升大版本），
> 应用版本 desktop-v0.x / pico-v0.x / harmony-v0.x；构建产物走 GitHub Releases，不入库。
> 打包命令：scripts/release.ps1（同时生成 VERSION.txt / SHA256SUMS / RELEASE-<ver>.md）。

## 0.2.0-rc.1（Phase 0 地基收口）

- 协议版本：v1（PROTO_VERSION=1；ClientCaps 0x08 / HostCaps 0x09 是能力追加，不升版本）
- 状态：rc（真机联调项见下方"未完成"，本机联调已通过）

### 内容

**能力协商（CAPABILITIES.md）**
- lrc-proto：新增 codec_bits/audio_bits、NegotiatedCaps（交集 + legacy 默认值），VIEW_ONLY 按"被控端声明即生效"处理。
- lrc-host：鉴权后 300ms 内收 ClientCaps、回 HostCaps；老客户端（不发 0x08）走 legacy：只块模式 + 多屏，不发窗口列表、不启视频/音频。
- lrc-client：发 ClientCaps（窗口/多屏/键盘/IME/帧率提示 + 视频解码能力；--audio off 时不声明音频）、收 HostCaps、按协商结果收流；VIEW_ONLY 时丢弃本地输入。
- PICO（Kotlin）/ Harmony（ArkTS）：同口径接入 ClientCaps/HostCaps；移动端不声明视频/音频，因此**被控端不再需要 --video off**。
- 被控端按能力门控视频编码器/音频回环/窗口列表，并处理 FRAME_RATE(0x36) 提示（受本机 --fps 钳制）。

**窗口模式被控端（PROTOCOL.md §5 / C1–C7，W-A 裁剪式）**
- 新增 crates/lrc-host/src/window.rs：Win32 窗口枚举（DWM 扩展边框、cloak/tool window/系统外壳过滤、跨屏标记）、会话内稳定 id（C7）、列表节流 ≥500ms（C1）、CaptureRect 节流 ≤10/s（C6）、最小化/关闭自动暂停或回桌面（C5）。
- session 集成：SelectWindow / 刷新哨兵 / 未知 id 回列表；视口切换先发 CAPTURE_RECT 再用 GDI 同步补一帧 FULL（C2，不依赖 DXGI 静止时有无新帧）；块坐标以视口左上角为原点（C3）；输入注入加 origin（C4）。
- 窗口模式 v1 只用块模式（视频 AU 是整帧语义，无 viewport）。

**一致性（conformance）**
- spec/vectors 扩为 caps/window/hmac/invalid 四组共 29 条向量；Rust 校验器 crates/lrc-conformance（decode→re-encode 逐字节、字段抽查、HMAC、非法输入必须拒绝）。
- PICO：ConformanceVectorsTest（直接读 spec/vectors）；Harmony：scripts/gen-vectors-ets.mjs 生成 ConformanceVectors.ets + Conformance.test.ets（CI 校验生成物无漂移）。

**验证与工程**
- 本机真实 lrc-host 联调：window-probe 新客户端 17 项 + 老客户端兼容 5 项全通过（scripts/verify-window-host.ps1）。
- 桌面主控端 ↔ 真实 host：能力协商生效（client features 0x17a、host 按协商启动 HEVC 编码器/关音频），块模式收流正常。
- 单元测试：cargo test --workspace 全绿（含 host 92 / client 53 / proto 25）；PICO testDebugUnitTest 97 项全通过。
- CI：.github/workflows/ci.yml（Rust Windows 全量 + Ubuntu 共享核心、PICO JDK17、向量同步、self-hosted 窗口实机）；
  Harmony 走 harmony-nightly.yml（self-hosted，变量 HARMONY_RUNNER=true）。

### 未完成 / 下一阶段

- PICO/Harmony 与真实 lrc-host 的窗口真机联调（C1–C7 客户端侧已实现，缺真机验收数据）。
- Harmony 本地单测未在本机执行（缺 DevEco/hvigor 工具链），CI 走 self-hosted。
- Linux 被控端（lrc-host-linux）暂未接 caps/窗口模式：Phase 0 只要求 Windows 被控端；Phase 1 主线 C 补齐。
- 媒体加密、发布签名仍在 Phase 3（见路线图 §9 决策门 G2）。
