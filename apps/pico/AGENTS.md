# LrcDesktop — PICO Spatial 远控客户端（lrc）

> **2026-12-05 已迁入单仓**：本文件中的 `D:\lrc` 指仓库根，`Y:\pico-desktop` 指 `apps/pico`。
> 从仓库根运行命令时，构建目录为 `apps/pico`；历史命令里的绝对路径仅作背景，不再直接复制执行。

PICO OS 6 / Spatial SDK 6.3.4 的可安装 APK，把 D:\lrc 的自研远控协议（lrc-proto）
在 Android 侧用 Kotlin 重新实现：连上 Windows 被控端 `lrc-host`，逐块解码桌面并显示在
平面 WindowContainer 里。M4 起支持**窗口模式**（只推单个窗口，目标 60 fps）。

> **2026-12-05 传输收敛**：移除 TCP 直连（`tcp`）。客户端保留两条路径：
> **`direct_udp`（打洞成功，媒体点对点）** 与 **`relay_udp`（打洞失败自动降级，媒体经 relay 转发）**。
>
> **2026-12-05 恢复 relay 兜底**：实测对称 NAT（手机热点 / CGNAT）与"同 NAT 但路由器不做
> hairpin"两种环境下打洞**物理上不可能成功**（relay 通告的地址与实际发包的源端口对不上，
> 且两端都要求回包源地址严格等于通告地址）。因此 `PathSelector` 在 2 秒打洞超时后
> **自动降级**到 relay 转发，任何 NAT 组合都能连上，代价是媒体多绕一跳 VPS。

- Project root: `Y:\pico-desktop`
- Package: `com.example.lrcdesktop.p3c9f2a17`（临时演示身份，正式发布前可改）
- Template: `planar`（DefaultWindowContainer，窗口 1080x640 dp）
- SDK: Spatial BOM 6.3.4 · compileSdk/minSdk 35 · Kotlin 2.1.20 · AGP 8.13.2
- Launch activity: `com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity`
- 规范：`docs/window-mode-spec.md`（窗口模式 v1）、`docs/p2p-transport-spec.md`（P2P v1，其中 relay/tcp 已废止）

## 当前能力（M1–M4）

传输与会话：
- **Link 抽象**：会话层只认 `direct_udp` / `relay_udp`；UDP 侧一个数据报 = 一条消息，消息体**不带**长度前缀
- **可靠 UDP**（`UdpLink`）：分片/重组、ACK/NACK、RTO 重传、1s PING 保活、6s 死链判定
  （大端线格式，逐函数对齐 `D:\lrc\crates\lrc-udp`）；relay 模式下每个数据报外包一层信封
- **P2P 信令与打洞**（`RelayClient`）：REGISTER/CONNECT/PEER_WANTS/KEEPALIVE、双向 0xFF 探测；
  `connectOrRelay` 在打洞失败时返回 relay 转发模式而不是抛异常
- **建链**（`PathSelector`）：信令地址解析 → CONNECT → 双向打洞（2 秒，与 lrc-host 的 `PUNCH_TIMEOUT` 一致）
  → 成功 `direct_udp`，失败**自动降级** `relay_udp`（`RelayEnvelope` 加 `0x10` 信封、剥 `0x90` 信封）
- HMAC-SHA256 握手（`ClientHello → ServerHello → AuthRequest → AuthResult`，protocol v1）
- **账号会话模式**（2026-12-05 起为唯一入口）：目录下发 `Grant{signal, room, secret, id}` 后，
  客户端发 `SESSION_HELLO`（带路由字节）→ `SERVER_HELLO` → 校验 `HOST_PROOF`（HMAC 转录：
  角色标签 + SESSION_HELLO + SERVER_HELLO）→ 回送 controller 证词作为 `AUTH_REQUEST`。
  被控密码不再参与握手

画面：
- 块模式收流：`LOSSLESS`（zstd + 左预测 / 调色板 8bit·4bit）、`JPEG`、`RAW`
- **H.264 视频通道（Phase 1 首版，2026-12-05）**：MediaCodec 硬解（`c2.qti.avc.decoder`）；
  不用 Surface/ImageReader（PICO 6.3 会 JNI abort），无 Surface + `getOutputImage` 读 YUV；
  bulk copy + 4 线程转换 20–22ms/帧；1080p 约 30fps、4Mbps；块/视频互切。
- **Opus 音频通道（Phase 1 首版，2026-12-05）**：AudioFrame.data 是 **Ogg 页**（host 用 ffmpeg ogg muxer），
  客户端拆页、取 OpusHead 作 csd-0、OpusTags 跳过、音频页载荷喂 `c2.android.opus.decoder`；
  解码 PCM 进抖动队列（>500ms 丢旧帧）→ AudioTrack 48k/2ch。
  **已暂停（2026-12-05）**：PICO 6.3 的 `c2`/`OMX` Opus 解码器都不产 PCM（无 output callback、
  AudioTrack 未创建；OpusHead 已核对有效 `4f70…0000`，48k/2ch）。客户端**暂不声明 AUDIO_OPUS**，
  代码保留；后续用 NDK libopus 解码再接回。
- 增量刷新：按脏块区域 `Bitmap.setPixels`，Compose `drawBehind` 缩放显示（含 letterbox）
- **窗口模式**：`WINDOW_LIST / SELECT_WINDOW / CAPTURE_RECT / FRAME_RATE` 四条新消息（不提升协议版本）
  - 收到 `CAPTURE_RECT` → 会话线程加锁重建帧空间 → 清脏区 → 补发 `REQUEST_FULL`
  - 能力探测：鉴权后 1s 内没收到 `WINDOW_LIST` 视为不支持，UI 隐藏“窗口”入口（零回归）
  - 切换超时：`SELECT_WINDOW` 后 3s 无 `CAPTURE_RECT` → 提示“对端未响应”
  - 非法视口（0 / >16384）忽略并保持当前视口
- 帧率：连接后发 `FRAME_RATE`（桌面 30、窗口 60）；连续 2 秒掉帧 >10% 自适应降到 45 → 30
- UI：窗口选择覆盖层（分页）、`返回桌面`、`窗口已最小化` 覆盖层、状态栏
  `窗口：<标题> W×H · fps · path=direct_udp · rtt`
- 输入：触摸/射线坐标 → viewport 局部坐标（对端负责加 origin），发送 MouseMove / MouseButton 左键
- **文本输入（2026-12-06）**：串流页「文本输入」框承接 PICO 系统键盘/语音听写，点「发送到远端」后
  按 Unicode 码点发 `KeyUnicode`（down+up）；Linux 被控端按 X11 keysym 用 XTEST 注入（中文/emoji 可用）
- **剪贴板同步（2026-12-06）**：`Clipboard(0x37)` 文本双向同步；本机剪贴板变化推给对端（与刚收到的
  远端文本相同则跳过，防回声），对端推来的写进本机。只有双方都声明 `CLIPBOARD`(bit7) 才启用
- 会话结束/断开后回到连接页；显示端尺寸来自 ServerHello

未实现（下一步）：音频真机出声验证、HEVC 视频、视频内存复用、物理键盘按键（Key/扫描码）、滚轮/右键/中键、
多屏切换、断线自动重连、窗口级采集（W-B）、多窗口并流。

## 关键文件

| 路径 | 职责 |
| --- | --- |
| `.../net/Wire.kt` | 小端 Reader/Writer，对应 `D:\lrc\crates\lrc-proto\src\wire.rs` |
| `.../net/Proto.kt` | 消息类型、编码/解码、InputEvent（含 KeyUnicode 文本）；窗口模式 4 条消息（0x33–0x36） |
| `.../net/ScreenBuffer.kt` | 块解码 + 帧空间（视口）切换；宽高/pixels/Bitmap 同锁保护 |
| `.../net/Link.kt` | `Link` 接口、`Path`（`direct_udp` / `relay_udp`）、`Endpoint`（信令+房间）、`LinkStats` |
| `.../net/UdpWire.kt` | 可靠 UDP 线格式（大端）纯函数：分片/ACK/控制包 |
| `.../net/UdpLink.kt` | 可靠有序 UDP（分片、ACK/NACK、RTO、保活、死链），`udp-driver` 单线程 + Selector；`relay` 参数控制信封模式 |
| `.../net/RelayClient.kt` | 信令编解码（小端）+ CONNECT/打洞；含自测用 HostSession |
| `.../net/PathSelector.kt` | 建链：解析信令 → 打洞（2s）→ 成功直连 / 失败降级 relay 转发 |
| `.../net/RelayEnvelope.kt` | relay 媒体信封：出站 `[0x10][dst_tag]`、入站剥 `[0x90][src_tag]`，对齐 `lrc-relay` |
| `.../net/LrcSession.kt` | 建链 → 握手 → 收流循环；窗口模式消息处理与回调；`linkFactory` 供测试注入 |
| `.../net/AccountPrefs.kt` | 账号登录状态（token/账号/设备名/device_id）；device_id 取 ANDROID_ID（16 位十六进制） |
| `.../net/DirectoryClient.kt` | 账号与设备目录客户端，逐函数对齐 `D:\lrc\crates\lrc-directory`（HTTPS 表单 + 制表符行，不是 JSON） |
| `.../net/DeviceCatalog.kt` | 设备名去重后缀、状态文案、路径中文名，对齐 `lrc-panel/src/devices.rs` |
| `.../net/SessionAuth.kt` | 账号会话双向证词（HMAC 转录），对齐 `lrc-transport/src/account.rs` |
| `.../content/HomePage.kt` | SpatialUI 面板（账号登录 + 设备列表）+ 流视图（窗口覆盖层、状态栏） |
| `app/libs/zstd-jni-1.5.6-8.aar` | zstd 解码（**本地 AAR**：Maven Central 直连很慢，已下载入库；含 arm64-v8a/x86_64 .so） |
| `.pico/accessibility/contract.json` | A11Y Contract（当前无 Entity/Attachment 组件，空契约） |

> `tools/fake-window-peer.py` 是旧的 TCP 伪造被控端，direct-only 后已不适用；
> 窗口模式回归改由 JVM 测试里的 `FakePeerServer`（loopback `UdpLink`）覆盖。

## 构建 / 安装 / 运行

```powershell
$env:JAVA_HOME = 'C:\Program Files\Microsoft\jdk-17.0.18.8-hotspot'   # JDK 25 会挂 AGP
cd Y:\pico-desktop
.\gradlew.bat assembleDebug
.\gradlew.bat testDebugUnitTest        # 102 个 JVM 单测（协议/传输/窗口模式/伪造对端/目录/会话证词/relay 信封）
.\gradlew.bat test                    # 同上

pico-cli emulator start --avd Pico_Emulator_6_2      # x86_64，API 36
adb -s emulator-5554 install -r app\build\outputs\apk\debug\app-debug.apk
adb -s emulator-5554 shell am start -n com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity
```

P2P 直连联调（真实 relay + host；媒体不走 relay）：

```powershell
D:\lrc\target\release\lrc-relay.exe --udp 0.0.0.0:7801 --stats
D:\lrc\target\ship\release\lrc-host.exe --password 1234 --audio off --video off --stats ^
  --signal 127.0.0.1:7801 --room 1234 --p2p direct
```

`--p2p direct` 下 host 只登记/打洞，不监听 TCP。打洞失败时两端都会自动降级到 relay 转发
（`path=relay_udp`），因此同 NAT / 对称 NAT / 手机热点下也能连上，只是媒体多绕一跳 VPS。

面板流程（对齐 Windows `docs/SPEC-PERSONAL-REMOTE.md`，2026-12-05 起**没有手动填地址的入口**）：

1. 账号登录（服务地址内置 `https://118.24.79.47`，请求 `/v1/login`）→ 本机以 16 位十六进制
   `device_id`（ANDROID_ID）登记，登录态存 `lrc.account` SharedPreferences
2. 首页「本机」卡片（只作控制端，心跳 `allow=0`）+「我的其他电脑」列表，状态文案与 Windows 一致
   （可连接 / 正在准备 / 被控已关闭 / 使用中 / 离线 · 最后在线）；10 秒心跳
3. 点「连接」→ `/v1/allocate` 拿授权 → P2P 打洞（2s）→ 失败自动降级 relay 转发 →
   会话专用密钥握手；**不向目录上报 `active`**（目录只接受被控端上报，控制端调用会 403）；
   `allocate` 报「设备使用中」时先回收本机遗留会话再重试一次
4. 断开/取消 → 控制端用 `/v1/end` 释放授权（`active`/`disconnected` 只由被控端上报）；
   连接中可取消，目标设备名始终可见

调试用 extras：`--es lrc.window 100`、`--ez lrc.minimize/picker true`、`--es lrc.connect <device_id>`、
`--es lrc.text <文本>`（连上后自动发一次 KeyUnicode，用于文本注入免点击联调）。
`--es lrc.clipsend <文本>`（连上后把这段文本当作本机剪贴板推给对端，用于剪贴板回路免点击联调）。
`lrc.connect` 可在头显不佩戴/无 UI 时自动连接目标设备（拿到目录快照后触发），用于音频/视频免点击联调。
已移除：`lrc.host`、`lrc.path`、`lrc.probe`、`lrc.signal`、`lrc.room`、`lrc.password`、`lrc.auto`。

## 验证状态（2026-12-05，direct + relay）

- `assembleDebug` 通过；`testDebugUnitTest` **102 个单测全部通过**（0 失败）
- 单测覆盖：
  - `UdpLinkTest`：回环直连、分片/重组、保活、死链、10% 丢包 + 20% 乱序
  - `RelayE2ETest`：REGISTER/CONNECT/PEER_WANTS + 双向打洞 → `direct_udp` 收发
  - `PathSelectorTest`：打洞成功、房间无人、信令非法/为空
  - `LrcSessionWindowE2ETest`：loopback `UdpLink` 注入，窗口模式全流程（不再依赖 TCP）
  - `RelayEnvelopeTest`：信封编解码与字节序；`FakeRelayServer` 真实转发 `0x10`→`0x90`，
    双向 1300B/300B 消息贯通；打洞成功时仍走 `direct_udp`（不误降级）
- **未验证**：
  - **已实测（2026-12-05，模拟器 + 真实目录 + 真实 host + 真实 relay）**：
    `打洞失败，降级 relay 转发` → `link established path=relay_udp` →
    `handshake ok, remote=1920x1080, path=relay_udp`，画面正常显示
    （`9 fps · path=relay_udp · rtt 22ms`）；打洞成功时同一路径为
    `path=direct_udp`（`15 fps · rtt 10ms`）。截图见 `docs/screenshots/remote-desktop-*.png`
  - relay 带宽/延迟未做长时压测（当前仅功能验证）
  - ~~真机/模拟器上的实际打洞~~ ✅ 2026-12-05 真机 direct_udp 打洞成功（模拟器仍会 NAT 成 127.0.0.1）
  - 真机 60 fps / 掉帧率（模拟器软件渲染只有 10–20 fps）
  - ~~输入回放~~ ✅ 2026-12-05 实测 `adb shell input tap` 经 PVR 虚拟输入映射进应用窗口（origin 校验 ±1px）；系统 SpatialUI 组件上的命中另论
  - 窗口覆盖层（选择器/最小化）截图：模拟器固件版本弹窗会在启动约 3.7s 后把应用窗口移出舞台
- 历史结果（2026-12-04，M4，保留作参考）：TCP/relay_udp 路径曾在模拟器 + 真实 host 上验证；
  这些路径已在 2026-12-05 移除，相关日志/截图不再代表当前版本。
- 踩坑记录：
  - `io.airlift:aircompressor` 在 Android 上崩溃（`sun.misc.Unsafe.ARRAY_BYTE_ARRAY_BASE_OFFSET` 不存在），改用 zstd-jni AAR
  - Gradle 直连 Maven Central 拉 zstd-jni 会卡住，已改为 `app/libs` 本地 AAR
  - 模拟器重启过一次（系统 `libspatial.foundation.so` 初始化崩溃），重启后自愈
  - `Selector.select(0)` 是**无限阻塞**（非阻塞轮询要用 `selectNow()`）——UdpLink 曾因此发不动队列
  - Android 的 `DatagramChannel` 没有 `write(ByteBuffer, SocketAddress)` 重载，必须用 `send()`
  - `WINDOW_LIST` 的窗口 id/尺寸是消息层**小端**，可靠 UDP 是**大端**，两套字节序不要混用
  - Kotlin 接口里加带默认实现的方法（未开 jvm-default）时，**匿名 object 实现**不会生成桥方法：
    运行期调用该方法会 `AbstractMethodError`。已开 `-Xjvm-default=all`；新增回调仍建议显式 override
  - 真机 adb 掉线（USB 供电/休眠）会让会话以「udp 对端 6s 无响应」断开；联调前先
    `adb shell svc power stayon true`，并保持应用在前台（后台会被系统限流/挂起）
  - **MediaCodec + ImageReader 的 Surface 输出在 PICO 6.3 上会 JNI abort**（NewDirectByteBuffer
    nullptr）：改用无 Surface 的 ByteBuffer 输出 + `getOutputImage`（COLOR_FormatYUV420Flexible）
  - **MediaCodec.start() 不能持业务锁**：回调线程要拿同一把锁会死锁（App 卡死、日志停在「启动」）
  - 逐字节 `ByteBuffer.get(i)` 转换 ~283ms/帧；按行 bulk copy + 4 线程 → 20–25ms/帧；
  三平面与输出 IntArray 已改**复用缓冲**（此前每帧分配 ~11MB）
  - **host 音频是 Ogg 页不是裸 Opus 包**：必须先拆页取 OpusHead 作 csd-0，直接喂 Ogg 页会
    `Opus 解码器错误 Error 0xe`（真机踩坑）

## 验收对照（规范条目）

| 规范 | 条目 | 状态 |
| --- | --- | --- |
| 窗口 | W1 单测随 `gradlew test` | ✅ 102 通过（含 conformance/VideoAu/Audio） |
| 窗口 | W2 无对端联调“选窗口→切视口→收流→回桌面” | ✅ `LrcSessionWindowE2ETest`（loopback P2P） |
| 窗口 | W3 真机 720p ≥58fps | ⏳ 真机窗口 1080p 30fps（受 HostCaps maxFps=30 限制，Phase 1 放宽后再验） |
| 窗口 | W4 视口切换 ≤300ms | ✅ 真机 211–226ms（switchMs 日志，含视口重建） |
| 窗口 | W5 对端不支持时入口不可见、整桌面零回归 | ✅ 单测覆盖能力探测 |
| 窗口 | W6 码率目标实测回填 | 🟡 窗口 824x485 已生效；码率待采样（可用 host/relay 统计） |
| P2P | A1 11.1 单测随 `gradlew test` | ✅ |
| P2P | A2 回环可靠性（含 10% 丢包） | ✅ `UdpLinkTest` |
| P2P | A3 TCP 零回归 | — 已移除 TCP |
| P2P | A4 路径在 UI/日志一致 | ✅ 状态栏显示 `path=direct_udp` / `path=relay_udp` |
| P2P | A5 任一路径失败 15s 内降级 | ✅ 打洞 2s 超时即降级 relay（单测覆盖） |
| P2P | A6 1 小时会话内存 <30MiB | ⏳ 未测 |
| 真机 | 桌面 direct_udp | ✅ B3110 真机 27–43fps / rtt 9–11ms（2026-12-05） |
| 真机 | 真机打洞 | ✅ direct_udp 打洞成功（第二次连接）；失败时自动 relay_udp |
| 视频 | V1 单测（VideoAu 编解码 + caps 声明） | ✅ VideoProtoTest / ConformanceVectorsTest |
| 视频 | V2 真机 H.264 1080p | ✅ 约 30fps、4Mbps、硬解 c2.qti.avc.decoder（2026-12-05） |
| 视频 | V3 内存/发热 30 分钟 | ⏳ 每帧分配 ~11MB，待复用缓冲后再长跑 |
| 音频 | A1 单测（AudioFrame 编解码 + caps） | ✅ AudioProtoTest / ConformanceVectorsTest |
| 音频 | A2 真机 Opus 出声 | ⏸ 暂停（MediaCodec 无 PCM；待 NDK libopus） |

## 约束

- 2D UI 只用 SpatialUI（`com.pico.spatial.ui.design.*`）+ `PicoTheme`，禁止 Material/Material3
- `androidx.compose.foundation:foundation` 被依赖排除：**没有** `LazyColumn`/`verticalScroll`/`clickable`，
  列表用 `Column/Row` + 设计组件分页实现
- 协议以 `D:\lrc\crates\lrc-proto` 为准；改协议先改 Rust 再同步 Kotlin
- 可靠 UDP / 信令线格式以 `D:\lrc\crates\lrc-udp`、`lrc-relay` 为准；
  relay 媒体信封（`0x10`/`0x90`）按 `lrc-relay` 实现，`dst_tag` 恒为 0（由 relay 按房间路由）
- **能力协商已接入**（Phase 0；Phase 1 起声明 H.264 + Opus）：鉴权后发 `ClientCaps`（窗口+多屏+键盘+
  输入法+帧率提示+H.264+Opus），收 `HostCaps` 后按协商结果工作；被控端按 caps 自动启停编码器（不再需要 `--video off`）。
  被控端声明 `VIEW_ONLY` 时本端丢弃所有输入事件。
- **面板比例跟随远端**（2026-12-05）：`Main.kt` 改用 `WindowContainer(defaultSize = WindowContainerSize(...))`，
  以 `WindowShape.aspect`（`onConnected` 时由 ServerHello 宽高更新）决定竖屏/横屏面板：
  手机 595x1280 → ~0.42m×0.9m；桌面 1920x1080 → 0.9m×0.5m。待真机验证重排是否即时生效。
- **窗口模式对端契约 C1–C7 已由 Windows `lrc-host` 实现**（W-A 裁剪式，crates/lrc-host/src/window.rs）：
  本机真实 host 联调通过（`D:\lrc\scripts\verify-window-host.ps1`，新客户端 17 项 + 老客户端兼容 5 项）。
  PICO 真机（B3110）已通过账号/建链/caps/桌面推流（direct_udp 27–43fps rtt9–11ms）+ 窗口模式 C1–C5
  （窗口列表、824x485 选择、输入 origin ±1px、返回桌面）；W4 211–226ms；W3 60fps 受 host caps 30
  限制、W6/A6 待补。复测脚本 `scripts\verify-pico-device.ps1`。
- conformance：`app/src/test/.../ConformanceVectorsTest.kt` 直接读仓库根 `spec/vectors/`（三端同一组向量；
  Gradle 注入 `lrc.spec.dir`，路径 `../../spec/vectors`）。

## 下一步（建议顺序）

1. 音频真机出声验证；视频内存复用/NDK NEON；HEVC；30 分钟稳定性（W3/W6/A6 随长跑回填）
2. ~~被控端实现窗口模式 C1–C7~~（已完成，2026-12-05）：下一步用 PICO 真机连 Windows host，
   联调窗口选择/拖动跟随/输入 origin，回填窗口模式规范 §3 的实测表
3. ~~MediaCodec 硬解 `VideoAu`（H.264）~~ ✅ 2026-12-05 首版（HEVC 待做；Surface/GLES 待优化）
4. 多显示器切换（DisplayList + SelectDisplay）、滚轮/右键/中键、断线自动重连
5. relay 兜底已恢复（2026-12-05）；后续可评估 relay 带宽成本，或在 VPS 侧加多路复用
