# lrc 发布记录

> 发布规则见 docs/PLATFORM-ROADMAP.md §10：协议版本 protocol-v1.x（能力追加不升大版本），
> 应用版本 desktop-v0.x / pico-v0.x / harmony-v0.x；构建产物走 GitHub Releases，不入库。
> 打包命令：scripts/release.ps1（同时生成 VERSION.txt / SHA256SUMS / RELEASE-<ver>.md）。

## 未发布（2026-12-24 鸿蒙远控修复）

- 鸿蒙单窗口按键附带目标，Windows 和 Linux X11 主机在执行前核对选窗及实时焦点。旧主机可切回整桌面使用键盘。[协议变更](spec/rfcs/0004-window-key.md)
- 修正切窗回执误认、同窗移动中断拖动、旧主机重选桌面误超时和最小化后返回桌面仍暂停的问题。切窗超时后需返回桌面确认或重连。
- 横竖屏标签与键盘按钮跟随页面状态更新。文字回执不再覆盖后续输入，发送失败时可恢复原文。整段填写时将 CRLF 转成 LF。

## 未发布（2026-12-23 鸿蒙手机主控）

- 远控页支持手动横竖屏、跟随系统旋转和收起工具栏。画面、光标和触摸坐标一起适配键盘占用的空间。
- 「键盘」唤起系统输入法，文字可预览后填写。回车、退格、方向键及 Ctrl 组合键单独发送。可按窗口保留草稿。新版主机采用 v1 整段输入回执，旧主机支持单行逐字输入。[操作与真机复核](apps/harmony/docs/05-手机横屏与键盘.md)

## 未发布（2026-12-23 PICO 远程窗口听写）

- PICO 可在每个窗口校对独立草稿、继续听写和撤销。按住手柄 X 或 F8 说话需在语音设置中启用。PPS 需要构建时配置应用 ID，也可使用系统识别或自行部署的电脑转写。[操作与验证](apps/pico/docs/dictation.md)
- PICO 和 Windows、Linux X11 主机通过 v1 可选能力 `TEXT_COMMIT` 协商整段输入。主机检查选窗、前台焦点与请求编号。仅限窗口单行输入可二次确认回车。旧主机保留手动逐字输入。[协议变更](spec/rfcs/0003-text-commit.md)
- PICO 双向剪贴板默认关闭，连接前可开启。Linux X11 整段填写仍会覆盖主机剪贴板。

## 未发布（2026-12-11：v2 实时媒体管线 · 默认启用）

- 协议版本：**PROTO_VERSION = 2**（客户端默认以 2 发起；host 接受 1/2，ServerHello.version=min(client,2)；仅当对端明确拒绝 v2（ServerHello.version=1 / AuthResult.reason=2）或 v2 媒体初始化失败时，对**本次连接**降级 v1 重试一次；瞬时超时/IO 继续 v2 重试，重连重新协商，v2 成功后清除兼容模式标记）。v1 线格式与行为不变。
- 握手与能力：AuthResult(ok) 后双端切 v2 framing（TCP 控制 0x80|len|payload、媒体 kind|len|payload；UDP 控制包外层 0x80、媒体数据报首字节 kind）；交换 MediaCaps(0x0A)/ContentHint(0x39)，协商 H.264+补丁层与 fps/fec 上限；ClockSync(0x38)、KeyframeRequest(0x19)、MediaControl(0x3A) 已接。
- 媒体路径：视频 AU→MediaPacket(0x81)+XOR FEC(0x83)；块模式→补丁 blob(0x82)+ANCHOR 基底（补丁模式编码线程只放 ANCHOR，避免 P 帧推进 client base）；client 重组/FEC/latest-wins/H.264 解码/补丁合成；50ms MediaFeedback(0x84) → host CC（仅 UDP VIDEO 态；TCP 按 §5.3 关闭 CC；PATCH 态不受视频 CC 惩罚）；补丁/ANCHOR 大帧 pacing（Windows/Linux 默认 8Mbps，Linux 可用 `LRC_V2_PACE_MBPS` 调 8–20）；Linux PATCH 态 FEC 自适应（10% 起步、丢包升高、无丢包回落）；dirty_pending 未确认快照 100ms 重发。
- 本机 e2e（Windows，同机 display 1 避递归）：TCP 与 UDP direct 均 proto=2、ANCHOR=1、静止/小动画补丁持续增长（v2_patch 数百）、v2_late=0、ClockSync offset/rtt 正常；UDP 持续运动场景 video_fps≈31。
- 测试：lrc-client 105、lrc-host 88、lrc-media 45、lrc-udp 48（Windows）/49（Linux）、lrc-proto 46、lrc-transport 15、lrc-linux 80（Linux；另有 2 个 X11 集成测试 ignored）、conformance verify 114；Windows `cargo check --workspace --all-targets` + `cargo test --workspace -- --test-threads=1`、Ubuntu `cargo check --workspace` + 跨平台/Linux 测试均通过；CI 已加对应门槛；examples 固定 v1。
- 已知限制：v2 不支持窗口模式/`--video off|hevc`（降级 v1）；Linux 端 CC 只控 FEC（LRC-010 决策），分辨率/帧率档只记日志；PATCH 补丁码率自适应与 text_tiles 优先未接；硬件编解码/采集/flip 呈现仍待 §12.2/§12.5；Linux host 已走 v2，Linux 控制端/PICO/Harmony 仍走 v1；client 暂用“本地首片到达 deadline + 关键帧 500ms 宽限”适配当前 ffmpeg 子进程延迟。

### 2026-12-11 问题台账修复（docs/ISSUES.md）

- **LRC-001**：客户端 v2 阶段 A 等 ServerHello 由 500ms 放宽到 1.5s；认证阶段 5s；超时/IO/解码失败归瞬时错误，继续 v2 重试（同路径最多一次），只有对端明确拒绝 v2 或媒体初始化失败才降级 v1；降级只在本次连接建立内生效，重连重新协商，v2 成功后清除兼容模式标记。
- **LRC-002**：Linux PATCH 态 FEC 进入补丁模式重置 10%，按 feedback 丢包每 200ms 升降（≥2% +5%、1–2% +2%），无丢包 3s 后回落，下限 5%、上限 `min(fec_max,50)`；只动 FEC，不动 target/step。
- **LRC-003**：Linux 补丁/ANCHOR 大帧按 8Mbps（`LRC_V2_PACE_MBPS` 可调 8–20）令牌桶摊开，发包前改写真实 `send_ts_us`；客户端补丁/ANCHOR deadline 计入 pacing 传输预算，避免正常 pacing 被误判 `late_drop`。
- **LRC-004/005**：`window_smoke` 加平台门；6 个 Windows-only crate 的 `windows` 依赖移入 target cfg，lib/bin 加非 Windows 空壳；CI 增加 Windows `cargo check --workspace --all-targets` 与 Ubuntu `cargo check --workspace` 门槛。
- **LRC-007**：同步 spec §15、RELEASES、YANFA2、CAPABILITIES 的 v2/Linux 现状表述。
- **LRC-009**：PATCH 维护自基底未确认 dirty tile 集合，每 100ms 重发完整快照，feedback 确认后清除；ANCHOR 未确认按规范重发，不再提前切基底。
- **LRC-010**：明确 Linux 端 CC 只控 FEC，编码码率/分辨率保持启动参数（规范与 YANFA2 同步）。
- **LRC-011**：`~/lrc-build` 转为 git 工作树（原 tar 快照已归档）；新增 `scripts/deploy-yanfa2.sh` 与 Windows 包装脚本；host 启动日志打印 git commit/构建时间；部署记录 commit/sha256/构建时间。

## 未发布（2026-12-10：v2 实时媒体管线 · 协议层与传输纯逻辑）

> 2026-12-11 已切换为默认 v2 会话（见上一条）；本条保留为协议层/传输层实现记录。

- 协议版本：新增 v2 定义（PROTO_VERSION_V2=2；SUPPORTED_MIN=1/SUPPORTED_MAX=2）；2026-12-11 起默认握手已切 v2，v1 仍作为兼容路径
- lrc-proto：新增 media 模块——MediaCaps（能力协商）、MediaPacket（44B 头/1155B 分片）、FecPacket（XOR FEC 块映射/生成/恢复）、MediaFeedback（50B）、ClockSync（RTT/offset/e2e）、KeyframeRequest/ContentHint/MediaControl、补丁 blob、frame_id 回绕比较、UDP/TCP 数据报分流、relay 信封剥/封；消息 ID 0x0A/0x19/0x38/0x39/0x3A 进 Message 枚举；46 项单测
- lrc-udp：新增 media 模块——首字节 demux（含 relay 5B 信封）、pacing 令牌桶（5ms/关键帧 2× 突发）、§8.2 延迟梯度 CC 状态机（200ms 节拍、step 0..4 固定阶梯、FEC 计入预算）、feedback 按 seq 去重；20 项 lib 单测 + media_loopback 集成测试 5 项（0/1/5% 丢包、单丢片块恢复率 ≥90%、同块双丢不崩溃）
- lrc-host：新增 media 纯逻辑模块（分类器/状态机/补丁层/发送队列），43 项单测，cargo test -p lrc-host 135 项全绿
- lrc-client：新增 media 纯逻辑模块（重组/FEC/latest-wins/会话时钟/feedback + 回路集成测试），31 项媒体单测，cargo test -p lrc-client 84 项全绿；当前两侧尚未接入 session/网络线程
- spec/vectors：新增 media(39)/caps-v2(11)/feedback(10)/fec(21)/clock(4) 共 85 条向量 + conformance 的 datagram/invalid_datagram/fec_recovery 校验；verify 114 条全绿，现有 4 组向量字节未变
- 未完成：NVENC/AMF/QSV/VAAPI 进程内编解码、DXGI/WGC/PipeWire 采集、flip/waitable 呈现、host/client 会话 v2 接入、PICO/Harmony 互操作、弱网/长跑真机验收（见 REALTIME-MEDIA.md §12/§13）

## 未发布（2026-12-07：移除 HDC 远控通道）

- 协议版本：不变（v1；该通道独立于 lrc-proto，不涉及线上消息与 PROTO_VERSION）
- 移除：crates/lrc-hdc（HdcBridge / VideoClient / InputClient）与两个 `lrc-hdc*` 可执行文件
- 移除：面板设备列表里的 HDC 行与「打开远控窗口」入口（含许可提示与独立远控窗口）
- 移除：随仓库内置的 hosScrcpy jar、hdc 工具链（`tools/`）与 THIRD-PARTY-NOTICES.md
- 移除：spec/HDC-REMOTE.md + RFC 0001、docs/HDC-REMOTE-IMPLEMENTATION.md、scripts/verify-hdc.ps1，发布脚本不再打包上述组件
- 影响：HarmonyOS 只保留 App 内自有协议通道；PC 面板设备列表只剩账号目录设备
- 依据：不再需要用 hdc 控制鸿蒙系统（2026-12-07）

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
