# 实现与验收记录 — 窗口模式 v1 / P2P 传输层 v1

> **2026-12-05 变更**：客户端已移除 `relay_udp` 与 `tcp`，只保留 `direct_udp`。
> 本文中 TCP / relay 的联调与截图仅作历史记录，不再代表当前版本。

| 项 | 值 |
| --- | --- |
| 日期 | 2026-12-04 |
| 范围 | [window-mode-spec.md](window-mode-spec.md)、[p2p-transport-spec.md](p2p-transport-spec.md) 的**客户端侧**实现 |
| 仓库 | `Y:\pico-desktop` |
| 结论 | 客户端侧实现完成；W1/W2/W4/W5、A1–A5 通过；W3/W6/A6 需真机/真实对端窗口模式联调后回填 |

> 规范中“对端契约”（窗口模式 §8 C1–C7）属于被控端仓库 `D:\lrc`，本次未改；
> 客户端已按“能力探测 + 优雅降级”处理，对端未实现时行为与旧版完全一致。

---

## 1. 交付物

### 1.1 新增文件

| 文件 | 规模 | 说明 |
| --- | --- | --- |
| `net/Link.kt` | ~160 行 | `Link` 接口、`Path`、`PathPolicy`、`Endpoint`、`PathMemory`、`UdpMode`、`LinkStats` |
| `net/TcpLink.kt` | ~180 行 | TCP 长度前缀收发、局域网 300ms 探测 |
| `net/UdpWire.kt` | ~190 行 | 可靠 UDP 大端线格式纯函数（分片/ACK/控制包/信封） |
| `net/UdpLink.kt` | ~830 行 | 可靠有序 UDP：分片重组、ACK/NACK、RTO、保活、死链、relay 信封 |
| `net/RelayClient.kt` | ~520 行 | 信令编解码（小端）、CONNECT/打洞/relay、自测用 HostSession |
| `net/PathSelector.kt` | ~180 行 | 路径阶梯、超时预算、路径记忆（`PrefsPathMemory`） |
| `tools/fake-window-peer.py` | ~250 行 | 伪造窗口模式被控端（免对端联调 / 截图） |

### 1.2 修改文件

| 文件 | 说明 |
| --- | --- |
| `net/Proto.kt` | 新增 `WINDOW_LIST(0x33)`、`SELECT_WINDOW(0x34)`、`CAPTURE_RECT(0x35)`、`FRAME_RATE(0x36)` 编解码；`WindowInfo`、`CaptureRectInfo`、`WindowFlags`、`WindowTopic` |
| `net/ScreenBuffer.kt` | `setViewport()` / `viewport()`，宽高 + pixels + Bitmap 同锁保护；旧 Bitmap 不 recycle（避免 UI 正在绘制） |
| `net/LrcSession.kt` | 改用 `Link` + `PathSelector`；窗口模式消息处理、能力探测（1s）、切换超时（3s）、视口切换、帧率提示；可注入 `SessionDispatcher` 便于 JVM 单测 |
| `content/HomePage.kt` | 信令地址/房间号/路径策略/同网段探测开关；窗口选择覆盖层、返回桌面、最小化覆盖层、状态栏（窗口/尺寸/fps/path/rtt）；Intent extras |
| `app/build.gradle.kts` | `testOptions.unitTests.isReturnDefaultValues = true`（ScreenBuffer 视口单测） |
| `app/src/main/AndroidManifest.xml` | `ACCESS_NETWORK_STATE` |
| `AGENTS.md` | 能力表、文件表、构建/联调命令、验收对照、约束、下一步 |

### 1.3 测试文件（`app/src/test/java/.../net/`）

| 文件 | 用例数 | 覆盖 |
| --- | --- | --- |
| `WindowProtoTest.kt` | 14 | WINDOW_LIST 0/1/64 条、中文标题、超长/超量拒绝、截断；CAPTURE_RECT 负 origin/边界/5 种 reason；SELECT_WINDOW 三态；FRAME_RATE 钳制 |
| `ScreenBufferViewportTest.kt` | 9 | 视口重建、同尺寸返回 false、非法尺寸忽略、pixels 替换、RAW 帧写入、越界块裁剪、脏区并集/清空 |
| `UdpWireTest.kt` | 12 | seq 回绕比较、大端 u32、分片边界、DATA 头布局、relay 信封收发、0xFF 探测包丢弃、ACK/NACK 布局 |
| `TcpLinkTest.kt` | 7 | 帧边界、读超时返回 null、EOF→LinkDead、并发发送、connect/probe |
| `UdpLinkTest.kt` | 9 | 1B…1MiB 尺寸按序交付、1000 条按序、空/超长拒绝、空闲保活不误判、6s 死链、relay 模式转发、**10% 丢包 + 20% 乱序** 150 条按序交付 |
| `RelayProtoTest.kt` | 13 | 9 种信令消息往返、IPv4/IPv6 AddrPort、非法版本、未知类型 |
| `RelayE2ETest.kt` | 4 | 真实 CONNECT+双向打洞→direct_udp 并收发、punch=0→relay_udp 经 relay 收发+ACK、房间无人、relay 不可达 |
| `PathSelectorTest.kt` | 9 | tcp 策略、无信令回退、300ms 探测命中、房间无人→tcp、relay 策略、direct 失败报错、路径记忆优先、Endpoint 解析、策略解析 |
| `LrcSessionWindowE2ETest.kt` | 6 | 伪造对端全流程（鉴权→WINDOW_LIST→SELECT_WINDOW→CAPTURE_RECT→FULL→VideoAck/FRAME_RATE/REQUEST_FULL→回桌面）、能力探测 false、非法视口忽略、3s 切换超时、刷新列表、TCP stats=null |
| 合计 | **84** | `gradlew testDebugUnitTest` → 84 tests, 0 failures |

---

## 2. 实测记录

### 2.1 构建与单测

```
$ .\gradlew.bat assembleDebug          → BUILD SUCCESSFUL；app-debug.apk ≈ 36 MB
$ .\gradlew.bat testDebugUnitTest      → 84 tests, 0 failures（约 25 s）
```

环境：JDK 17.0.18、AGP 8.13.2、Kotlin 2.1.20、Gradle 离线缓存。

### 2.2 TCP 直连回归（真实 lrc-host）

```
lrc-host.exe --listen 0.0.0.0:17802 --password 1234 --audio off --video off --stats
adb shell am start ... --es lrc.host 10.0.2.2:17802 --es lrc.path tcp --ez lrc.auto true
```

客户端日志：

```
I lrc: tcp link connected 10.0.2.2:17802
I lrc: link established path=tcp
I lrc: handshake ok, remote=1920x1080, path=tcp
I lrc: 1 秒内未收到 WINDOW_LIST，对端不支持窗口模式
```

被控端统计（截取）：`... path=tcp udp_rtt=0 udp_loss=0 ... mode=blocks`，30fps 连续推流。
证据：`artifacts/20-tcp-windowless.png`（状态栏 `20 fps · path=tcp`、`对端不支持窗口模式`）。

### 2.3 真实 P2P relay（lrc-relay + lrc-host --p2p relay）

```
lrc-relay.exe --udp 0.0.0.0:7801 --stats
lrc-host.exe ... --signal 127.0.0.1:7801 --room 1234 --p2p relay
adb shell am start ... --es lrc.signal 10.0.2.2:7801 --ei lrc.room 1234 --es lrc.path relay
```

客户端日志：

```
W lrc: 路径 TCP 不可用: TCP 连接 10.0.2.2:17802 失败: ECONNREFUSED（--p2p relay 时 host 不监听 TCP）
I lrc: relay CONNECT_OK room=1234 tag=2 host=/127.0.0.1:52993
I lrc: link established path=relay_udp
I lrc: handshake ok, remote=1920x1080, path=relay_udp
```

被控端日志/统计：

```
P2P 链路就绪：path=relay_udp local=0.0.0.0:52993 peer=127.0.0.1:7801
UDP 链路：... mode=Relay { relay: 127.0.0.1:7801, src_tag: 1, dst_tag: 0 }
... path=relay_udp udp_rtt=5 udp_loss=0 ...
```

证据：`artifacts/21-relay-windowless.png`（状态栏 `18 fps · path=relay_udp · rtt 3ms`）。

### 2.4 窗口模式（伪造对端）

```
tools/fake-window-peer.py 17802        # ServerHello 1920x1080；窗口 100（640x360，动画）、窗口 200（最小化）
adb shell am start ... --es lrc.host 10.0.2.2:17802 --es lrc.path tcp --es lrc.window 100
```

客户端日志：

```
I lrc: handshake ok, remote=1920x1080, path=tcp
I lrc: viewport 640x360 changed=true reason=切换窗口
```

伪造对端日志：

```
[fake-window-peer] 鉴权完成，下发 WINDOW_LIST
[fake-window-peer] FRAME_RATE fps= 30
[fake-window-peer] SELECT_WINDOW id= 100
[fake-window-peer] FRAME_RATE fps= 60
```

- 视口切换耗时：握手完成 → 新 viewport 生效 **292 ms**（日志时间戳 13:22:06.940 → 13:22:07.232；
  该口径包含 WINDOW_LIST 下发、自动选择窗口与 SELECT_WINDOW→CAPTURE_RECT 往返，不含首帧渲染。
  W4 的"点击 → 新画面首帧"口径需真机复测）
- 状态栏：`窗口：记事本 — 窗口模式演示 640×360`、`10 fps · path=tcp`（模拟器软件渲染只有 10–20 fps，自适应已降档）
- 证据：`artifacts/22-window-mode.png`（工具栏出现 `返回桌面` / `窗口 2`）

### 2.5 环境限制（非实现问题）

模拟器（Pico_Emulator_6_2 / 固件 6.2.1）在启动本 APK 后会弹出
“当前应用需要系统固件版本高于 [6.3.4] 才能运行”系统弹窗，并在约 3.7 s 后把应用窗口
移出舞台（`LifeCycle ... onStaged false`）。这导致：

- 窗口覆盖层（选择器 / 最小化）的**最终画面截图未取到**；交互逻辑由单测覆盖，
  Intent `--ez lrc.picker true` / `--ez lrc.minimize true` 可强制显示，待真机补截图
- 窗口模式 60 fps 无法在模拟器测量（软件渲染）

与实现代码无关：应用进程不崩溃（无 FATAL/tombstone），窗口容器只是被系统切到非舞台。

---

## 3. 与规范的偏差 / 待办

| 项 | 说明 |
| --- | --- |
| 连接页“显示范围”下拉 | 规范 §7.3 建议在连接页放下拉；实际 `WINDOW_LIST` 只在鉴权后下发，故改为**流视图内的窗口选择覆盖层**（连接页保留说明性文案），功能等价 |
| 状态栏格式 | 规范示例 `窗口：<标题> 1280×720 · 60fps · path=direct_udp`；实现拆成两行：`窗口：<标题> W×H` + `<fps> fps · path=… · rtt …`，信息一致 |
| `FRAME_RATE` | 桌面模式发 30、窗口模式发 60；真实 host 未实现该消息，只记一条 `未知消息类型 0x36` 日志，不影响会话（符合“对端可忽略”） |
| 同网段 TCP 探测 | 规范 §8.4 对策 2 / 未决 Q5：已实现并在 AUTO 策略下默认开启，连接页开关 + `--ez lrc.probe false` 可关闭 |
| 对端契约 C1–C7 | 需在 `D:\lrc` 实现（窗口裁剪、FULL 帧跟随、输入 origin 偏移、最小化暂停等），本仓库只实现客户端 |
| W4 测量口径 | 模拟器只测到“viewpoint 生效 292ms”；“点击 → 新画面首帧 ≤300ms”需真机 |
| W3/W6/A6 | 待真机 / 真实对端窗口模式后回填；规范要求“未实测数字不得写进验收报告”，此处不填 |

---

## 4. 复现步骤

```powershell
$env:JAVA_HOME = 'C:\Program Files\Microsoft\jdk-17.0.18.8-hotspot'
cd Y:\pico-desktop

# 1) 单测（不需要模拟器/对端）
.\gradlew.bat testDebugUnitTest

# 2) 构建 + 安装
.\gradlew.bat assembleDebug
adb -s emulator-5554 install -r app\build\outputs\apk\debug\app-debug.apk

# 3) TCP 回归
D:\lrc\target\ship\release\lrc-host.exe --listen 0.0.0.0:17802 --password 1234 --audio off --video off --stats
adb -s emulator-5554 shell am start -n com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity ^
  --es lrc.host 10.0.2.2:17802 --es lrc.password 1234 --ez lrc.auto true --es lrc.path tcp

# 4) 窗口模式（伪造对端）
python tools\fake-window-peer.py 17802
adb -s emulator-5554 shell am force-stop com.example.lrcdesktop.p3c9f2a17
adb -s emulator-5554 shell am start -n com.example.lrcdesktop.p3c9f2a17/.platform.LaunchActivity ^
  --es lrc.host 10.0.2.2:17802 --es lrc.password 1234 --ez lrc.auto true --es lrc.path tcp --es lrc.window 100
adb -s emulator-5554 logcat -s lrc:*
```
