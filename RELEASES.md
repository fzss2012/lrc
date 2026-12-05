# lrc 发布记录

> 发布规则见 docs/PLATFORM-ROADMAP.md §10：协议版本 protocol-v1.x（能力追加不升大版本），
> 应用版本 desktop-v0.x / pico-v0.x / harmony-v0.x；构建产物走 GitHub Releases，不入库。
> 打包命令：scripts/release.ps1（同时生成 VERSION.txt / SHA256SUMS / RELEASE-<ver>.md）。

## 未发布（HDC 远控通道，2026-12-05）

- 协议版本：不变（v1；HDC 远控独立于 lrc-proto，不新增消息、不改 PROTO_VERSION）
- 影响：新增 crates/lrc-hdc（HdcBridge / VideoClient / InputClient）+ 面板「HDC 远控」入口
- 真机链路验证：PLA-AL10 / HarmonyOS 7.0.0.111 / uitest 7.0.0.1 / 无线调试
  - 视频：server 变体 libscrcpy_server_unix_6.8 起流，gRPC onStart → Annex-B → H.264 解码首帧 1316×2832 BGRA
  - 输入：uitest agent 1.2.3（unix uitest_socket）touch JSON-RPC + uinput Home 生效
  - 错误码/清理/重连/静态画面不误判已接入规范 §3/§4/§7
- Huawei hosScrcpy jar 与 hdc 工具链内置在 `tools/`（个人自用/研究，禁止商用/再分发；见 THIRD-PARTY-NOTICES.md）；面板设备列表合并 HDC 真远控设备（选中「（HDC 真远控，需要开发者模式）」行 → 打开远控窗口），开箱可用
- 实现与验收细节：docs/HDC-REMOTE-IMPLEMENTATION.md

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
- **Harmony 真机联调（Mate 70 Pro+ / OpenHarmony 7.0.0.111）通过**：账号目录登录/心跳/allocate、relay 信令 + UDP 打洞 direct_udp、能力协商（window=true）、
  窗口模式 C1–C5（窗口列表/选择 626x653 窗口/输入 origin/最小化暂停/返回桌面），桌面 1920x1080 下 23–33 fps、解码 2.2–7.0ms、RTT 12–17ms。
- **修复 Harmony 目录心跳 bug**：util.TextEncoder 对空字符串返回 undefined 导致心跳崩溃、设备长期 offline（控制端列表永远为空）；
  改用项目纯 UTF-8 实现后恢复，并统一 SessionAuth 的 UTF-8 路径。
- **修复控制端越权上报**：控制端不应调用目录 active/disconnected（服务端只接受被控端上报，调用会 403）；PICO/Harmony 改为连接后不上报、结束用 end，日志 403 消失。
- 链路回退复验：Harmony 真机第二次连接打洞失败自动降级 relay_udp，1920×1080 桌面仍 29 fps。
- **Harmony 被控（投屏/协助）账号模式真机联调通过（2026-12-05）**：心跳 allow/ready 上线 →
  控制端 allocate → 被控端快照发现 pending → /v1/incoming 领 grant(secret) → 受管握手（managed=true）
  → /v1/active 上报 → 收到 ClientCaps 后回 HostCaps(VIEW_ONLY) → 断开用 /v1/end 释放占用；
  Windows 主控端（受管 lrc-client）打开 viewer 正常观看 Harmony 屏幕，目录状态 available→busy→available。
  新增 4 个 caps 单测（Harmony 单测 44/44）。
- Harmony 本地单测：40/40 通过（含新增 conformance caps/window/HMAC 向量测试）；本机 DevEco/hvigor 可直接跑。
- **Phase 1 主线 A 首版（2026-12-05）**：PICO H.264 硬解视频通道跑通——MediaCodec `c2.qti.avc.decoder`、1080p 约 30fps、4Mbps，
  真机流界面 35fps/rtt22ms（relay）；不依赖 Surface（PICO 6.3 ImageReader 会 JNI abort），CPU YUV 4 线程转换 20ms/帧。
  音频 Opus 通路代码保留但**暂停声明 AUDIO_OPUS**（PICO `c2`/`OMX` 解码器无 PCM 输出，待 NDK libopus）；
  视频 YUV/ARGB 已改为复用缓冲，正在做 30 分钟稳定性长跑。
  视频模式与块模式可互切，窗口模式仍走块模式（规范 v1）。
- PICO 真机（B3110 / PICO OS 6.3.1）：APK 安装、账号列表、连 Windows host（relay→direct_udp）、caps 协商、1920x1080 桌面 27–30fps/rtt10ms 通过；
  窗口列表（7–8 窗口、标题/尺寸/最小化/跨屏不可选）、选择 824x485 窗口（viewport 824x485 changed=true）、输入 origin（tap→光标反推 origin 与实际窗口一致）、返回桌面 都已在真机通过（C1–C5）；W4 视口切换实测 211–226ms（≤300ms）；
  修复真机崩溃（Kotlin 接口默认方法在匿名对象上抛 AbstractMethodError）。APK 已加 switchMs 日志用于 W4。
  注意：HostCaps maxFps=30 会限制窗口模式 60fps 目标，Phase 1 需放宽。
- 单元测试：cargo test --workspace 全绿（含 host 92 / client 53 / proto 25）；PICO testDebugUnitTest 97 项全通过。
- CI：.github/workflows/ci.yml（Rust Windows 全量 + Ubuntu 共享核心、PICO JDK17、向量同步、self-hosted 窗口实机）；
  Harmony 走 harmony-nightly.yml（self-hosted，变量 HARMONY_RUNNER=true）。

### 未完成 / 下一阶段

- PICO 与真实 lrc-host 的窗口真机联调：C1–C5 + W4 已真机通过；W3（窗口 60fps）受 HostCaps maxFps=30 限制、W6 码率与 A6 长跑待补。
- Harmony 被控只做投屏/协助（VIEW_ONLY，不做输入注入）；采集仍为 screenshot 单帧 10fps，未做长跑/弱网；自适应码率临时关闭（桌面客户端块模式不发 VIDEO_ACK）。
- **Harmony 被控画质**：连续 screenshot() 会触发系统隐私白罩；已改 **AVScreenCapture 原始 RGBA 流**（原生 lrc_capture.cpp），
  真机验证不再泛白、Windows 主控端画面正常；screenshot 仅作回退。状态栏录屏指示（红点+lrc）为系统强制显示。
  首帧约 3.2s、动态帧率/延迟待测；H.264 硬编待 Phase 2。
- Harmony 真机只做了单次窗口/桌面会话采样（1080p 下 23–33 fps），未做 30 分钟长跑与弱网/重连；CI 的 Harmony 单测仍走 self-hosted（本机 DevEco 已可手动执行）。
- Linux 被控端（lrc-host-linux）暂未接 caps/窗口模式：Phase 0 只要求 Windows 被控端；Phase 1 主线 C 补齐。
- 媒体加密、发布签名仍在 Phase 3（见路线图 §9 决策门 G2）。