# LrcDesktop — PICO Spatial 远控客户端（lrc）

PICO OS 6 / Spatial SDK 6.3.4 的可安装 APK，把 D:\lrc 的自研远控协议（lrc-proto）
在 Android 侧用 Kotlin 重新实现：连上 Windows 被控端 `lrc-host`，逐块解码桌面并显示在
平面 WindowContainer 里。M4 起支持**窗口模式**（只推单个窗口，目标 60 fps）与
**P2P 传输**（direct_udp → relay_udp → tcp 阶梯）。

- Project root: `Y:\pico-desktop`
- Package: `com.example.lrcdesktop.p3c9f2a17`（临时演示身份，正式发布前可改）
- Template: `planar`（DefaultWindowContainer，窗口 1080x640 dp）
- SDK: Spatial BOM 6.3.4 · compileSdk/minSdk 35 · Kotlin 2.1.20 · AGP 8.13.2
- Launch activity: `com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity`
- 规范：`docs/window-mode-spec.md`（窗口模式 v1）、`docs/p2p-transport-spec.md`（P2P v1）

## 当前能力（M1–M4）

传输与会话：
- **Link 抽象**：会话层不感知 TCP / UDP（P2P 规范 §4）；TCP 侧 4 字节小端长度前缀，UDP 侧一个数据报 = 一条消息
- **可靠 UDP**（`UdpLink`）：分片/重组、ACK/NACK、RTO 重传、1s PING 保活、6s 死链判定、relay 信封（大端线格式，逐函数对齐 `D:\lrc\crates\lrc-udp`）
- **P2P 信令与打洞**（`RelayClient`）：REGISTER/CONNECT/PEER_WANTS/KEEPALIVE、双向 0xFF 探测、失败自动转 relay
- **路径阶梯**（`PathSelector`）：`direct_udp → relay_udp → tcp`，带超时预算、降级日志、SharedPreferences 路径记忆（`lrc.path.last`）
- **同网段优化**：AUTO 策略下先 300 ms TCP 探测用户填的地址，命中直接走 tcp（P2P 规范 §8.4 对策 2，可在连接页/Intent 关闭）
- HMAC-SHA256 握手（`ClientHello → ServerHello → AuthRequest → AuthResult`，protocol v1）

画面：
- 块模式收流：`LOSSLESS`（zstd + 左预测 / 调色板 8bit·4bit）、`JPEG`、`RAW`
- 增量刷新：按脏块区域 `Bitmap.setPixels`，Compose `drawBehind` 缩放显示（含 letterbox）
- **窗口模式**：`WINDOW_LIST / SELECT_WINDOW / CAPTURE_RECT / FRAME_RATE` 四条新消息（不提升协议版本）
  - 收到 `CAPTURE_RECT` → 会话线程加锁重建帧空间 → 清脏区 → 补发 `REQUEST_FULL`
  - 能力探测：鉴权后 1s 内没收到 `WINDOW_LIST` 视为不支持，UI 隐藏“窗口”入口（零回归）
  - 切换超时：`SELECT_WINDOW` 后 3s 无 `CAPTURE_RECT` → 提示“对端未响应”
  - 非法视口（0 / >16384）忽略并保持当前视口
- 帧率：连接后发 `FRAME_RATE`（桌面 30、窗口 60）；连续 2 秒掉帧 >10% 自适应降到 45 → 30
- UI：窗口选择覆盖层（分页）、`返回桌面`、`窗口已最小化` 覆盖层、状态栏
  `窗口：<标题> W×H · fps · path=direct_udp|relay_udp|tcp · rtt`
- 输入：触摸/射线坐标 → viewport 局部坐标（对端负责加 origin），发送 MouseMove / MouseButton 左键
- 会话结束/断开后回到连接页；显示端尺寸来自 ServerHello

未实现（下一步）：MediaCodec 视频通道（H.264/HEVC）、键盘与输入法、滚轮/右键/中键、
多屏切换、音频、断线自动重连、窗口级采集（W-B）、多窗口并流。

## 关键文件

| 路径 | 职责 |
| --- | --- |
| `.../net/Wire.kt` | 小端 Reader/Writer，对应 `D:\lrc\crates\lrc-proto\src\wire.rs` |
| `.../net/Proto.kt` | 消息类型、编码/解码、InputEvent；窗口模式 4 条消息（0x33–0x36） |
| `.../net/ScreenBuffer.kt` | 块解码 + 帧空间（视口）切换；宽高/pixels/Bitmap 同锁保护 |
| `.../net/Link.kt` | `Link` 接口、`Path`、`PathPolicy`、`Endpoint`、`PathMemory`、`UdpMode`、`LinkStats` |
| `.../net/TcpLink.kt` | TCP 长度前缀收发 + 局域网 TCP 探测 |
| `.../net/UdpWire.kt` | 可靠 UDP 线格式（大端）纯函数：分片/ACK/控制包/信封 |
| `.../net/UdpLink.kt` | 可靠有序 UDP（分片、ACK/NACK、RTO、保活、死链），`udp-driver` 单线程 + Selector |
| `.../net/RelayClient.kt` | 信令编解码（小端）+ CONNECT/打洞/relay 模式，含自测用 HostSession |
| `.../net/PathSelector.kt` | 路径阶梯、超时预算、路径记忆（`PrefsPathMemory`） |
| `.../net/LrcSession.kt` | 建链 → 握手 → 收流循环；窗口模式消息处理与回调 |
| `.../content/HomePage.kt` | SpatialUI 连接页（地址/密码/信令/房间/策略）+ 流视图（窗口覆盖层、状态栏） |
| `app/libs/zstd-jni-1.5.6-8.aar` | zstd 解码（**本地 AAR**：Maven Central 直连很慢，已下载入库；含 arm64-v8a/x86_64 .so） |
| `tools/fake-window-peer.py` | 伪造窗口模式被控端（TCP 17802），免对端联调/截图用 |
| `.pico/accessibility/contract.json` | A11Y Contract（当前无 Entity/Attachment 组件，空契约） |

## 构建 / 安装 / 运行

```powershell
$env:JAVA_HOME = 'C:\Program Files\Microsoft\jdk-17.0.18.8-hotspot'   # JDK 25 会挂 AGP
cd Y:\pico-desktop
.\gradlew.bat assembleDebug
.\gradlew.bat testDebugUnitTest        # 84 个 JVM 单测（协议/传输/窗口模式/伪造对端）
.\gradlew.bat test                    # 同上

pico-cli emulator start --avd Pico_Emulator_6_2      # x86_64，API 36
adb -s emulator-5554 install -r app\build\outputs\apk\debug\app-debug.apk
adb -s emulator-5554 shell am start -n com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity
```

被控端（本机测试，TCP）：

```powershell
D:\lrc\target\ship\release\lrc-host.exe --listen 0.0.0.0:17802 --password 1234 --audio off --video off --stats
```

P2P relay 联调（真实 relay + host，客户端 --es lrc.path relay）：

```powershell
D:\lrc\target\release\lrc-relay.exe --udp 0.0.0.0:7801 --stats
D:\lrc\target\ship\release\lrc-host.exe --listen 0.0.0.0:17802 --password 1234 --audio off --video off --stats ^
  --signal 127.0.0.1:7801 --room 1234 --p2p relay
```

窗口模式无对端联调（伪造被控端，窗口视口 640x360，含动画）：

```powershell
& "$python" Y:\pico-desktop\tools\fake-window-peer.py 17802
```

调试/自动化入口（免点击）：Activity intent extras

```powershell
# TCP 直连 + 自动连接
adb shell am start -n com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity ^
  --es lrc.host 10.0.2.2:17802 --es lrc.password 1234 --ez lrc.auto true --es lrc.path tcp

# P2P relay（--ei lrc.room 是 int，也接受 --es）
adb shell am start -n com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity ^
  --es lrc.host 10.0.2.2:17802 --es lrc.password 1234 --ez lrc.auto true ^
  --es lrc.signal 10.0.2.2:7801 --ei lrc.room 1234 --es lrc.path relay

# 窗口模式联调：自动选窗口 100；--ez lrc.minimize/picker 强制覆盖层（截图用）
... --es lrc.window 100 --ez lrc.minimize true
```

策略 `lrc.path`：`auto | direct | relay | tcp`（默认 auto）；`--ez lrc.probe false` 关闭同网段 TCP 探测。

## 验证状态（2026-12-04，M4）

- `assembleDebug` 通过；APK ~36 MB（含 SpatialUI + zstd 原生库）
- **84 个 JVM 单测全部通过**（`gradlew testDebugUnitTest`，0 失败，含 10% 丢包 + 20% 乱序可靠性用例）
- 模拟器 + 真实 `lrc-host`（TCP）：`handshake ok, remote=1920x1080`、`path=tcp`，30fps 连续收流；
  真实 host 不认 `FRAME_RATE(0x36)` 只记日志，不影响会话
- **真实 P2P**：`lrc-relay.exe` + `lrc-host --p2p relay`，模拟器客户端 `path=relay_udp`，
  host 侧统计 `path=relay_udp udp_rtt=5 udp_loss=0`，UDP 上完成握手并稳定收流
- **窗口模式**（伪造对端 `tools/fake-window-peer.py`）：`SELECT_WINDOW(100)` → 视口切到
  640×360（日志 `viewport 640x360 changed=true reason=切换窗口`，握手完成→视口生效 292 ms）→ 收 full 帧；
  状态栏显示 `窗口：记事本 — 窗口模式演示 640×360 · 10 fps · path=tcp`
- 能力探测：真实 host 下 1s 后 `对端不支持窗口模式`，UI 无“窗口”按钮（W5 零回归）
- 截屏：`artifacts/20-tcp-windowless.png`、`21-relay-windowless.png`、`22-window-mode.png`
- **未验证**：
  - 真机 60 fps / 掉帧率（模拟器软件渲染只有 10–20 fps，自适应已自动降档）
  - 真机 direct_udp 打洞（模拟器出站被 NAT 成 127.0.0.1，无法构造打洞场景；打洞逻辑由回环 relay 单测覆盖）
  - 输入回放（`adb shell input tap` 不会进入 Spatial 窗口的 Compose 命中测试，需真机手柄射线或系统级鼠标注入）
  - 窗口覆盖层（选择器/最小化）截图：模拟器固件版本弹窗会在启动约 3.7s 后把应用窗口移出舞台，来不及截图
- 踩坑记录：
  - `io.airlift:aircompressor` 在 Android 上崩溃（`sun.misc.Unsafe.ARRAY_BYTE_ARRAY_BASE_OFFSET` 不存在），改用 zstd-jni AAR
  - Gradle 直连 Maven Central 拉 zstd-jni 会卡住，已改为 `app/libs` 本地 AAR
  - 模拟器重启过一次（系统 `libspatial.foundation.so` 初始化崩溃），重启后自愈
  - `Selector.select(0)` 是**无限阻塞**（非阻塞轮询要用 `selectNow()`）——UdpLink 曾因此发不动队列
  - Android 的 `DatagramChannel` 没有 `write(ByteBuffer, SocketAddress)` 重载，必须用 `send()`
  - `WINDOW_LIST` 的窗口 id/尺寸是消息层**小端**，可靠 UDP 是**大端**，两套字节序不要混用

## 验收对照（规范条目）

| 规范 | 条目 | 状态 |
| --- | --- | --- |
| 窗口 | W1 单测随 `gradlew test` | ✅ 84 通过 |
| 窗口 | W2 无对端联调“选窗口→切视口→收流→回桌面” | ✅ `LrcSessionWindowE2ETest` |
| 窗口 | W3 真机 720p ≥58fps | ⏳ 待真机 |
| 窗口 | W4 视口切换 ≤300ms | ✅ 视口生效 292ms（模拟器；首帧口径待真机） |
| 窗口 | W5 对端不支持时入口不可见、整桌面零回归 | ✅ 真实 host 验证 |
| 窗口 | W6 码率目标实测回填 | ⏳ 待真机（真实 host 无窗口模式） |
| P2P | A1 11.1 单测随 `gradlew test` | ✅ |
| P2P | A2 回环可靠性（含 10% 丢包） | ✅ `UdpLinkTest` |
| P2P | A3 TCP 零回归 | ✅ assembleDebug + 模拟器收流 |
| P2P | A4 三条路径在 UI/日志一致 | ✅ UI 状态栏 `path=`，日志同值 |
| P2P | A5 任一路径失败 15s 内降级 | ✅ 房间无人→tcp、relay 不可达→tcp（单测） |
| P2P | A6 1 小时会话内存 <30MiB | ⏳ 未测 |

## 约束

- 2D UI 只用 SpatialUI（`com.pico.spatial.ui.design.*`）+ `PicoTheme`，禁止 Material/Material3
- `androidx.compose.foundation:foundation` 被依赖排除：**没有** `LazyColumn`/`verticalScroll`/`clickable`，
  列表用 `Column/Row` + 设计组件分页实现
- 协议以 `D:\lrc\crates\lrc-proto` 为准；改协议先改 Rust 再同步 Kotlin
- 可靠 UDP / 信令实现以 `D:\lrc\crates\lrc-udp`、`lrc-relay` 为准（本仓库为 Kotlin 移植，需保持线格式兼容）
- 视频通道到来前，被控端需 `--video off`（否则客户端只认块模式）
- 窗口模式协议只在客户端实现：真实 `lrc-host` 尚无 `WINDOW_LIST/CAPTURE_RECT`，对端契约 C1–C7 待 Rust 侧补齐

## 下一步（建议顺序）

1. 真机验证输入（手柄射线/扳机/键盘）与 direct_udp 打洞；回填 W3/W6/A6 实测数据
2. 被控端（D:\lrc）实现窗口模式对端契约 C1–C7，联调真实窗口裁剪与输入 origin 偏移
3. MediaCodec 硬解 `VideoAu`（HEVC/H.264）→ 替换块模式作为主路径
4. 多显示器切换（DisplayList + SelectDisplay）、滚轮/右键/中键、断线自动重连
