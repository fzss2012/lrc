# 实测数据（本机：RTX 3080 Ti / EPYC 7542 / 双 1920×1080）

> 复现命令都在文末。所有数字都是 `--release` 构建实测，不是估算。

## 1. M1 端到端（真实 DXGI 采集 + 真实客户端窗口）

| 场景 | 线上字节 | 备注 |
|---|---|---|
| **完全静止**（测试画面 static） | **0 B/s**（min=0，avg≈500 B/s 全是光标/ack） | 零变化零发送成立 |
| **连续打字**（每 112 ms 追加 1 字符） | **≈ 2.1 KB/s = 16.8 kbps** | 一次变化只发 1–2 个块 |
| **高速滚动**（全宽 400px 条带每帧上移） | ≈ 300 KB/s = **2.43 Mbps** | intra-only 的最坏情况；M2 用 P 帧解决 |
| **网页视频/照片流**（x.com 信息流自动播放） | 6–50 Mbps 剧烈波动 | 块内 JPEG 对视频内容必然爆；M2 换 H.264 |

帧率：host 采集 30–60 fps（`--fps` 可调），client 呈现 30–60 fps。
画面正确性：`PrintWindow`/屏幕合成截图与源屏逐区域一致，文字锐利（无损块生效）。

### 1.1 稳定性（30 秒纯静止长跑）

| 指标 | 结果 |
|---|---|
| 30 s 内线上字节 | **370 B**（≈15 B/s，全部是 ack/ping） |
| host 内存 / 句柄 | 61.0 MB → 61.0 MB；516 → 518 |
| client 内存 / 句柄 | 52.3 MB → 52.1 MB；542 → 545 |
| host CPU（30 s 累计） | 0.67 s ≈ 单核 2.2% |
| client CPU（30 s 累计） | 0.17 s ≈ 单核 0.6% |

### 1.2 M2 视频通道（mandelbrot 全屏运动画面，真实 host + 真实 client）

| 指标 | 实测 |
|---|---|
| 块模式（同内容） | 约 29–41 Mbps |
| **视频模式（HEVC NVENC 4 Mbps CBR）** | **2.2–3.1 Mbps** |
| 码率降幅 | **≈10×** |
| 客户端管线延迟 `lat_ms` | **42–48 ms**（含 NVENC 编码 ~20 ms + 客户端软解 ~14 ms） |
| 视频帧率 | 15–21 fps（受 ffplay 的 mandelbrot 生成速度限制，不是链路限制） |
| 模式切换 | 播完 1–2 秒内自动切回 `mode=blocks`，客户端同步 |
| 码流合法性 | host 侧把 AU dump 后 `ffprobe` → `codec_name=hevc 1920x1080 nb_read_frames=92`，与发出的 AU 数一致 |

### 1.3 全量验收（`scripts/acceptance.ps1`，2026-11-07 最终一轮：7/7 全通过）

```
[PASS] release 构建        — cargo build --release --workspace OK
[PASS] 单元测试            — 199 个测试通过 / exit=0
[PASS] 静止零发送          — min=0 B/s
[PASS] 办公打字 ≤1.0 Mbps  — avg=373.4 kbps
[PASS] 视频模式（码率受控） — mode=video 11/12 秒, video_kbps avg=837
[PASS] 视频管线延迟 <60ms  — lat_ms avg=41.6（21 个采样）
[PASS] 停播后自动回块模式   — blocks 3/3
```

### 1.3.1 最终验收（`scripts/acceptance.ps1`，2026-11-07 收尾轮：5/5 + 构建 + 199 单测）

```
[PASS] 静止零发送            — min=0 B/s
[PASS] 办公打字 ≤1.0 Mbps    — avg=216.3 kbps
[PASS] 视频模式（码率受控）   — mode=video 12/12 秒, video_kbps avg=866
[PASS] 视频管线延迟中位数<60ms — median=32.6 ms, p90=40.1 ms
[PASS] 停播后自动回块模式     — 4/4
```

### 1.4 M4 传输层（`scripts/verify-p2p.ps1`，本机 loopback + 真 relay）

| 阶段 | host path | client path | relay 转发字节 | 说明 |
|---|---|---|---|---|
| `--p2p auto` | **direct_udp** | **direct_udp** | **0** | 打洞成功，**媒体完全不经过 relay**（云上只跑信令） |
| `--p2p relay` | **relay_udp** | **relay_udp** | **1,854,501 B** | 强制降级，relay 正常转发 |

- direct 路径实测：`udp_rtt 14–23 ms`、`udp_loss 0`、30 fps、3,117 块解码正常
- relay 路径实测：`udp_rtt 2–12 ms`、`udp_loss 23–39‰`（relay 单线程转发在忙时会丢包，靠 `lrc-udp` 重传补回，画面不烂）
- `lrc-udp` 自测：回环 1000 条消息 15.1 MB/s；**注入 10% 丢包仍 1000 条全量有序不重复**（重传 51.9%）

### 1.6 跨公网实测（腾讯云 118.24.79.47，2026-11-07）

> 这是第一次**真实跨公网**跑通：Windows 端 host + client，信令与中继都在公网 VPS 上。
> ⚠️ 两台 peer 都在**同一个 NAT 后面**（同一台机器），所以打洞必然失败（家用路由器不做 hairpin），
> 得到的是 `relay_udp` —— **这不代表真实两端网络的打洞成功率**。

| 指标 | 实测 |
|---|---|
| 路径 | **`relay_udp`**（两端都是） |
| 帧率 | 30 fps 稳定 |
| 客户端接收 | 1.6 – 2.3 Mbps |
| `udp_rtt` | **82 – 88 ms**（VPS 在北京，本机 ping ≈39 ms，经 relay 往返符合预期） |
| `udp_loss` | 24 – 29‰（relay 单线程转发在 ~2.8k pps 下会丢包，`lrc-udp` 重传兜住，画面正常） |
| relay 转发量 | 12 秒转发 **32.7 MB / 34,397 包**；两阶段累计 **88 MB** |
| 会话稳定性 | `reconnects=0`，`decoded_blocks` 持续增长，无花屏 |

#### 1.6.1 修复「Relay 带宽放大」之后（同日）

初测发现 **relay 转发量是应用层的 4.12×**（用户 VPS 流量多付 4 倍）。根因在 `lrc-udp` 的 8 处重传策略问题
（RTO 下限 100ms ≈ 公网 RTT、忙时无 RTT 样本、ack_bits 只有 32 位窗口却无限在途、NACK 20ms 早于 RTT 等）。
修复后复测：

| 指标 | 修复前 | 修复后（两次） |
|---|---|---|
| 放大率 | **4.12×** | **0.85× / 0.81×**（≈1.0） |
| 客户端 `udp_loss`（块模式） | 256‰（25.6%） | **88–99‰** |
| 客户端 `udp_loss`（视频模式） | **294–322‰（29–32%）** | **10–11‰（1%）** |
| 视频模式 `lat_ms` | 72–88 ms | 72–77 ms |
| 视频模式 `video_fps` | 12–16 | 11–19 |

`lrc-udp` 本地回归：11 个测试全绿；10% 丢包仍 1000 条全量有序；WAN 仿真（RTT≈90ms）0% 丢包 1.02×、3% 丢包 1.22×。

**P2P 直连（`direct_udp`）仍未验证**：需要在**两个不同网络**的机器上跑（例如一台接家庭宽带、一台用手机热点）。
脚本已支持远端 relay：`scripts/verify-p2p.ps1 -RelayHost <IP> -SshTarget ubuntu@<IP> -SshKey <key>`。

### 1.5 M4 弱网验收（`scripts/verify-p2p-lossy.ps1`：udp-proxy 注入丢包 + 20ms 延迟）

| 丢包设定 | path | fps | 解码块 | 码率(client) | udp_rtt | udp_loss | 重连 | relay 转发 |
|---|---|---|---|---|---|---|---|---|
| 0% | relay_udp | 7 | 6,188→9,463 | 1,453 kbps | 58.8 ms | 0‰ | 0 | 2.7 MB |
| 5% | relay_udp | 7 | 6,072→8,850 | 1,547 kbps | 59.6 ms | **46‰** | 0 | 4.3 MB |
| 10% | relay_udp | 7 | 6,040→8,824 | 1,501 kbps | 55.1 ms | **70‰** | 0 | 5.1 MB |

- **会话全程不中断**，码率最差只为基线 1.06×（要求 <1.5×）
- **断线重连**：全丢 14 秒 → 客户端「链路保活超时」判死 → 重连 1 次 → 恢复 **fps 30**
- 首屏优化：大块帧拆成 ≤32 KB 多条消息后，5% 丢包下首屏从 **5 s → 1 s**

## 2. 采集（`capture-probe`）

| 指标 | 数值 |
|---|---|
| 静止态 grab() 返回 None 比例 | **99.9%**（3 s 内 331,954 次调用只有 345 帧；timeout=0 时 idle 单次 4 µs） |
| 有帧时采集耗时 | avg 3.4 ms（map 0.8 ms + blit 0.4 ms，其余在等桌面更新） |
| dirty rect | avg 1.2/帧，max 4；99.7% 的帧走"只回读脏区并集" |
| 块哈希 | 510 块 1049 µs；50 块 84 µs（按脏区限哈希后基本可忽略） |
| 光标轮询 | 无变化 3–18 µs；抓形状 176–532 µs（仅句柄变化时） |

## 3. 编码（`lrc-bench`，真实桌面帧 1920×1080，510 块）

| 场景 | 变化块 | 每帧字节 | 折算 @30fps | 编码耗时 |
|---|---|---|---|---|
| static | 0 | **0** | 0 | 0.9 ms |
| typing（重负载版） | 16.1 | 4,245 | 1.02 Mbps | 1.8 ms |
| scroll（每帧 7px） | 58.1 | 27,666 | 6.64 Mbps | 4.5 ms |
| full（整屏重编） | 298.5 | 119,998 | 28.8 Mbps | 16.5 ms |
| video（整屏视频） | 510 | 1,313,123 | 315 Mbps | **174 ms（5.7 fps）** |

**策略对比（同一批脏块）**：混合策略 vs 全 JPEG → typing 省 **5.44×**、scroll 2.93×、full 3.14×；
但 video 场景混合反而差 2.7×（平滑图像块无损不划算）→ `lossless_ratio_limit` 由 0.55 收到 0.20。

**结论**：intra-only 块编码够用且非常适合办公/文字，但**视频类内容必须走 NVENC H.264/HEVC**（CPU 单线程 JPEG 对 1080p 全屏只有 5.7 fps）。

## 4. 与调研报告预期的对照

| 项 | 报告预期（§5.2） | 实测 | 结论 |
|---|---|---|---|
| 办公 idle | ≈0 | **0 B/s** | ✅ 达成 |
| 办公打字 | 0.3–1.0 Mbps | **16.8 kbps** | ✅ 远优于预期（只发真正变化的块） |
| 网页滚动 | 1.5–3 Mbps | 2.4 Mbps（实际 e2e）/ 6.6 Mbps（bench 重负载） | ⚠️ 边缘，需 M2 |
| 1080p 视频 | 3–6 Mbps | 6–50 Mbps | ❌ 必须 M2（H.264 硬编） |

## 5. 复现命令

```powershell
cd D:\lrc
cargo build --release
# 采集层
target\release\capture-probe.exe --display 1 --seconds 3 --timeout 0
# 编码层（离线基准，60 秒）
cargo run --release -p lrc-bench -- --frames 120
# 端到端像素 + 静止码率
powershell -NoProfile -File scripts\verify-e2e-v2.ps1 -HostDisplay 1 -ObserveSeconds 8
# 办公场景带宽（会用测试画面覆盖被采集那块屏）
powershell -NoProfile -File scripts\measure-phase.ps1 -Mode typing -HostDisplay 1
```

## 6. Phase 0 真机联调（2026-12-05，Harmony 主控 → Windows 被控）

> 口径：release 构建的 lrc-host（--managed，经个人账号目录 + relay 信令）→ HarmonyOS 真机
> HUAWEI Mate 70 Pro+（PLA-AL10，OpenHarmony 7.0.0.111 / API 26，Wi-Fi）。单次会话采样，
> 不是 30 分钟长跑（长跑见 Phase 1 验收项）。

| 指标 | 桌面模式 1920x1080 | 窗口模式 626x653 |
|---|---|---|
| 显示帧率 | 23-33 fps（多数秒 >=30） | 22-30 fps |
| 解码耗时 | 2.2-7.0 ms/帧 | 2.4-5.6 ms/帧 |
| 上屏 flush | 2.3-3.8 ms | 2.5-3.2 ms |
| 绘制 | 0.2-0.7 ms | 0.2-0.6 ms |
| 接收码率 | 1.1-2.6 Mbps（办公窗口变化） | 1.1-2.6 Mbps |
| RTT | 12-17 ms | 12-17 ms |
| 丢包 | 0-1‰（重传 0-1） | 0-1‰ |
| 链路 | **direct_udp**（打洞成功，媒体不过 relay） | 同左 |
| 目录心跳 | HTTP 200，约 30-60 ms / 10 s | — |

窗口模式契约（C1-C5 真机验证）：

| 项 | 实测 |
|---|---|
| C1 窗口列表 | 展示 6 个窗口，中文标题/尺寸正常，跨屏窗口标「跨显示器（不可选）」 |
| C2 CaptureRect->FULL | 选择 626x653 窗口后状态栏变「626x653 · 窗口：远程控制服务」，画面只显示该窗口 |
| C3 视口坐标 | 窗口内容以视口左上角为原点，无错位 |
| C4 输入 origin | 窗口在 (208,208) 时点手机屏中心 -> Windows 光标 (528,565)；窗口移到 (288,268) 后同一点 -> (602,625)，Δ=(74,60) 约等于窗口位移 (80,60) |
| C5 关闭/最小化 | 最小化后帧率降到约 4 fps（暂停推流），恢复后回到 29 fps；返回桌面后状态栏恢复「1920x1080 · 桌面」 |
| C6 节流 | 单测覆盖（移动合并 + 100ms 节流）；真机移动窗口只触发少量 CaptureRect（无刷屏） |

同时验证：能力协商（HostCaps features=0x17f，window=true/viewOnly=false）、账号目录
登录/心跳/allocate、relay 信令 + UDP 打洞（直连 direct_udp 与打洞失败自动降级 relay_udp 两条路径都验证过，relay 路径 1920×1080 约 29 fps）。控制端越权调用 /v1/active 的问题已修
（PICO/Harmony 连接后不再上报 active，结束会话用 end）。

### 6.1 真机发现并修复的 Harmony 目录心跳 bug

Harmony 端 DirectoryClient.escape 曾用 util.TextEncoder.create('utf-8').encodeInto(value)：
真机（API 26）对空字符串返回 undefined，而心跳的 tcp/tunnel/active_* 恰好是空串，
于是每次心跳都抛 Cannot read property length of undefined，设备一直 offline、控制端
设备列表永远为空（与基线「Harmony 账号未真实验证」一致）。改为项目自带纯 UTF-8 实现
（net/Utf8.ets）后心跳恢复，设备状态 offline -> disabled（被控开关关），列表立刻出现其他设备。
SessionAuth 的 UTF-8 也统一到同一实现，避免同类空串边界。

### 6.2 PICO 真机（2026-12-05）

> 设备：PICO B3110（product swan，PICO OS 6.3.1 / Android 16，Spatial SDK 6.3.4），
> adb over USB；对端同 Windows lrc-host（--managed，个人账号）。APK：0.2.0-rc.1 debug。
> 真机 UI 自动化：pico-cli semantic（interact query/perform）+ pico-cli capture；脚本
> `scripts\verify-pico-device.ps1`。

| 项 | 结果 |
|---|---|
| 账号 | 已登录（fzss），设备列表 6 台，目标 `DESKTOP-KB56TG8` 可连接 |
| 建链 | 多次会话：relay_udp（打洞失败降级）与 **direct_udp**（打洞成功）都跑过 |
| 握手 + caps | remote=1920x1080；HostCaps features=0x17f、window=true、viewOnly=false |
| 桌面推流 | **27–43 fps · direct_udp · rtt 9–11ms**（流界面状态栏，主机负载不同）；relay 路径 39fps/rtt18ms |
| 窗口列表（C1） | 「窗口 7」入口；列表 7 个窗口，中文标题/尺寸/最小化标记/跨屏「不可选」正确，分页 1/2 |
| 选择窗口（C2/C3） | 选 1920x1080 窗口 → 状态栏 `窗口：… 1920x1080`；选 **IP Connection 824x485** → 状态栏 `视口 824x485 · 切换窗口`，日志 `viewport 824x485 changed=true ... switchMs=211~226` |
| 返回桌面（C5） | ✅ 点击「返回桌面」后状态栏回到 `桌面 -` |
| 输入 origin（C4） | ✅ 真机 `adb shell input tap` 经 PVR 虚拟输入映射进应用窗口：tap(900,900)/(1080,1080)/(1250,1250) → Windows 光标 (891,635)/(960,704)/(1024,769)；反推窗口 origin≈(548,295)，与实际窗口 (541,294)+边框≈(548,301) 一致（±1px） |
| 视口切换延迟（W4） | ✅ **211 / 221 / 224 / 226 ms**（SELECT_WINDOW→CAPTURE_RECT 生效，含视口重建），≤300ms 目标达标 |

真机发现并修复：
1. 新增 `LrcSession.Listener.onCapabilities` 默认方法在**匿名对象**实现上没有 JVM 桥方法，
   收到 HostCaps 时 `AbstractMethodError` 崩溃 → 监听器显式 override + `-Xjvm-default=all`。
2. W3（窗口 720p ≥58fps）受**对端 caps 的 maxFps=30** 限制：host 在 HostCaps 里声明 30，
   窗口模式请求 60fps 也不会超过 30；Phase 1 需按视口/窗口模式放宽 maxFps（例如窗口模式 60）。
3. 连续操作时 Spatial UI 每秒刷新，旧 semantic node 会 stale → 自动化改为「现场 query + 立即点击」重试。

> 截图说明：PICO 的「截屏」是空间相机画面（含透视/房间），不是面板内容；功能证据以 semantic
> 状态 + app 日志为准（captures/pico-verify/*.png 仅作现场参考）。

### 6.2.1 PICO 视频通道（Phase 1 首版，2026-12-05）

| 项 | 实测 |
|---|---|
| 解码器 | `c2.qti.avc.decoder`（MediaCodec 硬解，H.264） |
| 码流 | 16667 B/AU × ~30 AU/s ≈ **4.0 Mbps CBR**（host `--video-bitrate 4M`） |
| 解码帧率 | **≈30 fps**（与 host 视频帧率一致）；流界面状态 `35 fps · rtt 22ms`（relay 会话） |
| YUV→ARGB | 单线程 283ms/帧 → bulk copy 三平面 + **4 线程按行切片 = 20–25 ms/帧**（1080p）；三平面/输出 IntArray 已复用 |
| 尺寸 | 1920x1080（Image stride=1920、slice-height=1080） |
| 互切 | 静止/块模式与视频模式互切：客户端同时处理 VideoFrame 与 VideoAu；选窗后 host 强制块模式 |

真机踩坑与修复（都已在代码注释里标注）：
1. **不要用 Surface + ImageReader.getPlanes()**：PICO OS 6.3 上会 JNI abort（
   `NewDirectByteBuffer nullptr`，`ImageReader$SurfaceImage.getPlanes`）。改为无 Surface 输出 +
   `COLOR_FormatYUV420Flexible` + `getOutputImage` 读 YUV 平面。
2. **MediaCodec.start() 不能持业务锁**：start 期间回调线程要拿同一把锁会死锁（表现为 App 卡死、
   日志停在「解码器启动」）。改为 start() 在锁外执行，started 标志在 start 返回后置位。
3. **逐字节 `ByteBuffer.get(i)` 太慢**（~140ns/像素）：按行 bulk copy 到 ByteArray + 多线程转换。

已知待优化：每帧分配 IntArray(8MB)+三个平面 ByteArray（~11MB/帧，30fps 约 330MB/s GC 压力）；
下一步改成环形复用 + 可选 NDK NEON 转换；音频（Opus→AudioTrack）尚未实现。

### 6.2.2 PICO 音频通道（Phase 1 暂停，2026-12-05）

| 项 | 实现 / 实测 |
|---|---|
| host 编码 | ffmpeg Ogg Opus，32kbps，每 20ms 一个 **Ogg 页**；前两页 OpusHead/OpusTags |
| 客户端解码 | 拆 Ogg 页 → OpusHead 作 csd-0 → `c2.android.opus.decoder` → PCM |
| 播放 | AudioTrack 48k/2ch PCM16，抖动队列 3 帧预缓冲，积压 >500ms 丢旧帧 |
| 单测 | AudioProtoTest（AudioFrame 线格式）+ caps 断言 ✅ |
| 真机出声 | ⏸ **暂停**：OpusHead（`4f70…0000`，48k/2ch）、解码器启动、输入回调 50 包/s 都正常；`c2.android.opus.decoder` 与 `OMX.google.opus.decoder` 都无 output callback，AudioTrack 未创建。已试 48000Hz 配置/csd-0±csd-1/OMX，均无输出；下一步 NDK libopus |

踩坑：AudioFrame.data 不是裸 Opus 包而是 Ogg 页，直接喂解码器会 `Error 0xe`；必须先提取 OpusHead 作
csd-0 并拆出音频页载荷。解码器 / AudioTrack 的启动也必须避免持业务锁调用 MediaCodec.start()。

### 6.3 Harmony 被控（投屏/协助）真机数据（2026-12-05）

> 设备：HUAWEI Mate 70 Pro+（采集 1316×2832，编码长边上限 1280 → 帧空间 595×1280）；
> 主控：Windows `lrc-client`（`--managed`，账号模式）；链路：relay_udp（打洞失败自动降级）。

| 指标 | 实测 |
|---|---|
| 上线发现 | 心跳 allow/ready=1 后目录 `available`；控制端 allocate 后本机快照出现 pending session |
| 受管握手 | `/v1/incoming` 200 → REGISTER_OK → 握手 `ok=true managed=true` → `/v1/active` 200 |
| 能力协商 | ClientCaps `features=0x17e` → HostCaps 回 `VIEW_ONLY`（日志「已回 HostCaps（VIEW_ONLY）」） |
| 首帧 | 差分 10×20 块，47.8 KB 载荷 / 49.6 KB 帧消息（595×1280） |
| 发送码率 | 约 1.5–2.0 Mbps（10 fps 目标下） |
| 主控端显示 | Windows viewer 窗口正常显示 Harmony 屏幕（截图 viewer5.png，颜色/布局正确） |
| 断开释放 | 关闭 viewer 后目录 `available`（会话行删除）；被控端回到等待下一次连接 |
| 帧率问题 | 自适应把 fps/质量压到 4 fps/q40：桌面客户端块模式不发 VIDEO_ACK，host 按 0 收到处理；已改为被控端固定 fps/质量（adaptive=false） |
| 画质限制（已解决） | 连续 `screenshot()` 会触发 HarmonyOS 屏幕隐私白罩（整屏泛白）。已改 **AVScreenCapture 原始 RGBA 流**：真机验证设备屏幕不再泛白，Windows 主控端画面颜色正确；状态栏显示系统录屏指示（红点 + “lrc”，系统强制）。 |
| AV 采集 | 594×1280（stride 2560），首帧约 3.2s；静态画面 1fps/约 44–53kbps（差分零发送）；停止后录屏指示消失、`/v1/end` 释放。 |

注：本表是功能联调口径；帧率/延迟/长跑等量化指标等 AVScreenCapture 采集通路接入后再测。
