# 远程桌面帧率审查（2026-12-10）

> **范围**：Windows 主控端（`lrc-client`）↔ 被控端（Windows `lrc-host` / Linux `lrc-host-linux`）的采集→编码→传输→解码→呈现全链路；重点解释"远程桌面时帧率低"。
> **方法**：只读代码审查（工作区 `96916d1` + 未提交剪贴板改动，剪贴板与帧率无关）+ 历史日志 + 2026-12-10 对当前 yanfa2 会话的现场采样。**未改代码、未重启任何服务**。
> **结论强度**：标【已证实】的结论可直接在代码/现场数据中复核；标【待实测】的需要加计时点或压测确认。

---

## 0. 结论摘要（先看这 6 条）

1. **"fps 低"并不总是真的低。** host/client 的 `fps` 字段统计的是"带变化块/视频 AU 的帧数每秒"，静止或只有光标移动时本来就是 0–3；`client` 的 `fps` 甚至按 `VideoFrame` **消息**计数，大帧被 32KB 分片后会被高估。看帧率前必须先排除统计口径（见 §3.9）。
2. **默认上限就是 30fps，而且能力协商没有真正执行。** host `--fps/--video-max-fps` 默认 30；HostCaps 的 `max_fps` 只填 30 且不用于发送；client 发的 `FrameRate{60}` 被钳回 30；Linux host 完全不处理这条提示。想要 60fps 必须两端显式配置，且当前实现只能到约 44–49fps（见 §3.3、§3.6）。
3. **块模式有两个独立硬顶，叠加后正好是 5–10fps 量级：**
   - Windows 块编码是**单线程逐块**（510 块/帧，实测 174ms/帧 = **5.7fps**；Linux 已并行，Windows 未移植）；
   - client **每 1 秒才发一次 `FrameAck`**，host 的 8MB 未确认窗口意味着全屏块帧（约 1.31MB/帧）最多约 **6fps**；UDP 层 256KB 窗口在高 RTT 下还会再压。
4. **视频模式在现场只有 18.2fps，远低于 60fps 配置。** 2026-12-10 现场：host 已配 `--fps 60 --video-max-fps 60`；块模式在小变化段可到 37–40fps，大面积变化段 13–22fps（735 块/帧、4.6–7.2Mbps）；一进入 video 模式，**连续 85 个采样稳定在 18.2fps**（0.5–1.4Mbps）。进视频/请求 IDR 会**重启 ffmpeg 进程（约 300ms）**，切换还会触发整帧重发。现场数据不能证明 video 一定比 blocks 慢（两者都落在 13–22fps 量级），但 video 在 60fps 目标下只有 18fps 是明确的硬伤，且根因尚未定位。
5. **窗口模式被硬编码为块模式**（视频通道禁用）。1080p 窗口全屏变化同样受 5.7fps 限制；实测 626×653 窗口 22–30fps 与此吻合。
6. **传输不是当前现场的主因**：现场 `relay_udp`、RTT 53–73ms、`udp_loss=0`；1.5–2Mbps 远低于 TCP/UDP 窗口上限。历史日志里的低值段大多是 idle/小变化；但 TCP/SSH 高 RTT 段的 active 均值确实更低（约 10fps），host 在 TCP 下持锁阻塞写、ack 只有 1Hz，属于"雪上加霜"而非唯一根因。若被控机本身是通过 RDP 会话访问，DXGI 可能拿不到帧（见 §3.10），这是另一类问题。

---

## 1. 现场证据（2026-12-10 20:43–21:26 KST，yanfa2）

被控机：Ubuntu 24.04 / X11 `:1` / RTX 5090 / 32 核，`lrc-panel-linux` 拉起的 host：

```
lrc-host-linux.real --listen 127.0.0.1:7800 --managed --display :1 --monitor DP-1
  --fps 60 --video auto --video-bitrate 4000000 --video-max-fps 60
  --tcp-listen --signal 118.24.79.47:7801 --room 880956780 --p2p auto
  --peer-wait 10 --stats
```

主控端：本机 `lrc-client --managed --title yanfa2`，客户区 1920×1080，链路 `relay_udp`。

| 指标（host `--stats`） | 数值 |
|---|---|
| 会话时长 / 路径 | 约 39 分钟 / **relay_udp** |
| RTT / 丢包 | **53–73ms / 0‰** |
| 有变化帧的秒数 / 活跃均值 | 1698 秒 / **15.8fps**（峰值 55fps） |
| video 模式采样 | 128 个（约 2 分钟；其中 **85 个稳定 18.2fps**，会话初 30fps） |
| `video_drop`（编码邮箱丢帧） | 164（会话内有几次突发） |
| 块模式小变化段 | 37–40fps、123–131 块/帧、0.6–0.8Mbps |
| 块模式大面积变化段 | 13–22fps、523–735 块/帧、**4.6–7.2Mbps** |
| 切模式日志 | 21:06、21:08、21:13（两次）、21:18、21:20 多次进出 video；21:20:39 进 video 后持续到 21:22:10 |

**可以确定的事实**：
- 采集循环本身没有停在 30fps：块模式下 `idle_frames + fps ≈ 41–49/s`，与 `--fps 60` 的节拍一致。
- 用户看到画面时，屏幕内容大多是"小面积变化"（聊天/编辑器刷新），host 只发变化帧，所以 stats `fps` 经常只有 3–13。
- **小变化时**块模式可到 37–40fps；**大面积变化时**降到 13–22fps、码率 4.6–7.2Mbps；随后 host 按"码率判据"切 video（为省带宽），video 只有 18.2fps。现场尚不能证明 video 一定比 blocks 慢（两者都落在 13–22fps 量级），但 video 在 60fps 配置下只有 18fps 是明确异常，且同秒内 `video_kbps` 只有 0.5–1.4Mbps，说明瓶颈不在带宽。
- 18.2fps 的 55ms/帧由哪一段吃掉，现有 stats 无法归因（video 模式没有 `enc_us_max`，ffmpeg 未开 `LRC_VIDEO_DEBUG`）。这是 §3.5 的待实测项，不是已定论。

> 现场只读取了 `--stats` 输出、host 进程参数与 client 窗口尺寸；做过一次窗口截图仅用于确认客户区，未纳入本报告、未外传。未修改被控机上的任何文件或服务。

---

## 2. 帧率链路模型：每一段的上限

```
DXGI/X11 采集 → 块哈希差分 → 块编码(zstd+JPEG) / 整帧视频编码
      → TCP/UDP 发送（窗口+ack） → 收包解码 → D3D11 呈现(60Hz vsync)
```

| 阶段 | 关键代码 | 这段的上限（1080p） | 现场/文档 |
|---|---|---|---|
| 采集 | `crates/lrc-capture/src/lib.rs`；`crates/lrc-linux/src/capture.rs` | X11 全帧 SHM + 8MB 拷贝 + alpha；约 3.5–7ms/帧 | Linux 实测 3.5ms（`docs/LINUX.md:21`） |
| 差分 | `lrc-host/session.rs:2586-2608`；`lrc-host-linux.rs:2429` | 510 块哈希约 1.05ms（Windows 只扫脏区候选；Linux 每帧全扫） | `docs/MEASUREMENTS.md:126` |
| 块编码 | `lrc-host/session.rs:2664`（串行）；`lrc-host-linux.rs:2053/2081`（并行） | **Windows 174ms/帧 = 5.7fps**；Linux 16 线程理论 ~11ms | `docs/MEASUREMENTS.md:137` |
| 发送（块） | `session.rs:37/2534`；`lrc-client/src/window.rs:57/1067` | 8MB 未确认 / 1s ack ≈ 8MB/s；1.31MB/帧 → **约 6fps** | 本次审查确认 |
| 发送（UDP 层） | `crates/lrc-udp/src/lib.rs:145/149` | 256KB 在途 / RTT：20ms≈12.8MB/s、35ms≈7.3MB/s、100ms≈2.6MB/s | 现场 60–90KB/帧，不受限 |
| 视频编码 | `lrc-host/video.rs:300-344`；`lrc-video/src/ffmpeg.rs:1009-1042` | 1 进 1 出同步等 AU；IDR 靠重启进程（~300ms） | 现场 **18.2fps**（待归因） |
| 客户端解码 | `lrc-client/src/net.rs:1054-1092` | 单收包线程逐块 JPEG/zstd；每块 `vec![0;need]` | 常规差分块 20–50 块/帧，不是瓶颈 |
| 呈现 | `lrc-client/src/window.rs:442-461`；`lrc-render/src/lib.rs:367-373` | 8ms 定时器 + `Present(1)` vsync，上限约 60Hz | 与 18fps 现象无直接冲突 |

**帧时间预算**：30fps = 33.3ms/帧。全屏 510 块串行编码 174ms 已超预算 5 倍；即使并行到 16 线程，仍要再扣掉采集、哈希、发送和网络窗口。

---

## 3. 发现（按严重度排序）

### 3.1【P0｜已证实】Windows 块模式单线程逐块编码，全屏变化 5.7fps

**证据**
- `crates/lrc-host/src/session.rs:2662-2694`：`for &(idx, hash) in &changed { ... lrc_codec::encode_block(...) }`，一条采集线程串行编码所有变化块。
- `crates/lrc-codec/src/lib.rs:155-185`：每个块先做无损（zstd+左预测），无损不够小再算 JPEG，两者取小——视频类内容通常两块都算，这是 174ms 的主要来源。
- `docs/MEASUREMENTS.md:129-142`：full 场景 298.5 块/16.5ms；video 场景 510 块/**174ms（5.7fps）**。
- Linux 已实现 `encode_blocks_parallel`（`crates/lrc-linux/src/bin/lrc-host-linux.rs:2053-2091`，最多 16 线程），Windows 未移植。

**影响**：本机实测任何"全屏/大面积变化"（视频、滚动、拖窗、切桌面）在块模式下上限 5.7fps；`--fps` 再高也没用。窗口模式同样走块模式，1080p 窗口也会撞这个顶。

**修复**
1. 把 Linux 的并行编码移植到 Windows（按 `changed` 切片、无锁写各自 slot；失败回退单线程）。
2. 线程池常驻，不要每帧 `scope.spawn`（Linux 当前每帧现场 spawn，见 §3.6）。
3. 编码线程与采集线程解耦：采集线程只做差分，编码/发送走双缓冲流水线，避免编码耗时吃掉下一帧采集。

**验证**：`lrc-bench` 的 full/video 场景 + host 每帧 `encode_ms`；目标 1080p 510 块 ≤ 20ms（≥50fps）。

---

### 3.2【P0｜已证实】客户端 1 秒一次 `FrameAck` + host 8MB 在途窗口，把全屏块吞吐压到约 6fps

**证据**
- `crates/lrc-client/src/window.rs:52-57`：`TICK_INTERVAL_MS = 1000`；`window.rs:1060-1071`：只有 `on_tick` 每秒发一次 `FrameAck`（带 `recv_bytes`）和 `Ping`。
- `crates/lrc-host/src/session.rs:37`：`MAX_INFLIGHT_BYTES = 8MB`；`session.rs:2534-2543`：`ack_fresh() && inflight > 8MB` 就丢帧，并把 `track.scan_all = true`，下一帧全盘重哈希/重编。
- `session.rs:342-352`：`ack_fresh` 只在最近 2 秒有 ack 时可信；`inflight = sent_bytes - ack_bytes`（`232-236`）。
- `crates/lrc-udp/src/lib.rs:145-149`：UDP 层另有 32 条/256KB 在途窗口。

**影响**
- 全屏块帧约 1.31MB（510×64×64 JPEG 量级），8MB/1s ≈ **6.1 帧/秒**；超过就被丢帧，且丢帧后 `scan_all` 导致下一帧全量重扫，形成"越卡越重"的正反馈。
- 8–10fps 的历史日志段若每帧 100–300KB，8MB/s 对应 27–80fps，不会触发；所以这一条解释的是**全屏块**，不是所有低 fps。
- UDP 256KB 窗口在高 RTT 下对全屏帧同样致命（100ms RTT ≈ 2fps），但对现场 60–90KB/帧的 UI 内容不构成限制。

**修复**
1. `FrameAck` 改为 **每 50–100ms 或每 N 帧**发送（统计行仍保持 1s）；Ping 可继续 1s。
2. host 的流控优先用 **UDP 层在途窗口**（真实网络窗口），不要用"1 秒前的 ack"做应用层硬闸。
3. 丢帧后不要 `scan_all` 全量重扫；记录哪些块已发送，下一页只补差（或直接丢帧并让下一次采集的脏区自然覆盖）。
4. 为块帧增加"帧结束/分片计数"语义（见 §3.9），避免 client 统计和 RequestFull 误判。

**验证**：固定一帧 510 块，分别用 1s / 100ms ack 压测 host `sent_frames`、`dropped`、`scan_all` 次数；期望 100ms 下本机回环 ≥ 25fps。

---

### 3.3【P0｜已证实】默认 30fps + 能力协商上限没有真正执行

**证据**
- `crates/lrc-host/src/cli.rs`：`DEFAULT_FPS = 30`、`DEFAULT_VIDEO_MAX_FPS = 30`（`docs/USAGE.md:78-83` 同口径）。
- `crates/lrc-host/src/session.rs:893`：HostCaps `max_fps = args.fps`；`caps` 只用于日志和协商，**发送路径不检查**。
- `crates/lrc-host/src/session.rs:2243-2250`：client 的 `FrameRate{60}` 被 `args.fps.min(hint)` 钳到 30；video 同理。
- `crates/lrc-proto/src/caps.rs`：`max_fps` 取双方较小值，但没有执行点。
- Linux host 完全不处理 `Message::FrameRate`（`crates/lrc-linux/src/bin/lrc-host-linux.rs` 无该分支），现场 60fps 靠 `--fps 60` 命令行硬给。

**影响**：默认体验就是 30fps 上限；移动端（PICO/Harmony）的 60fps 请求默认被打回 30；文档里"60fps"与实际不一致，容易误判为故障。

**修复**
1. 明确 `--fps/--video-max-fps` 是唯一事实上限，并在 HostCaps、客户端提示、文档三处统一。
2. 需要 60fps 的场景（窗口模式/PICO）按 `spec/CAPABILITIES.md` 的契约真正执行 `max_fps`；超出时在 stats 里打一条 `fps_capped_by=host|client`。
3. Linux host 处理 `FRAME_RATE` 提示（至少记录并用于日志），或明确声明"忽略"。

**验证**：两端都不给 `--fps` 时，host 日志与 client stats 一致显示 30；给 60 时能观察到 44–49fps（见 §3.6），不能到 60 则说明存在未定位的节拍损耗。

---

### 3.4【P0｜已证实】窗口模式被硬编码为块模式，视频通道禁用

**证据**
- `crates/lrc-host/src/session.rs:2049-2050`："窗口模式 v1 只用块模式" → `mode_switch.force_blocks()`。
- `session.rs:2081-2085`：`window_active && mode == Video` 强制回块模式。
- `session.rs:2269`：`want_owned = mode == Video && window_viewport.is_none()`；`session.rs:2620-2622`：`can_enter_video` 要求 `window_viewport.is_none()`。

**影响**：窗口模式播视频/滚动时只能走块编码，1080p 窗口仍受 §3.1 的 5.7fps 限制；626×653 小窗口约 110 块 → 约 37ms/帧 → 27fps，与 `docs/MEASUREMENTS.md:174-177` 的 22–30fps 一致。用户"选窗口看视频就卡"是设计限制，不是网络问题。

**修复**
1. 中期：按视口裁剪整帧后送视频编码器（编码器按视口尺寸创建），实现窗口模式视频。
2. 短期：窗口模式 UI 明示"窗口模式为块模式，动态内容建议回桌面模式"，避免用户误以为故障。
3. 拖动/缩放跟随（`RECT_THROTTLE/FOLLOW_POLL = 100ms`，`crates/lrc-host/src/window.rs:30-34`）期间每个新视口都 `force_full` + 同步 GDI 抓帧，建议增量更新或拖动结束后再重同步。

**验证**：同一窗口内播放 1080p 视频，观察 `mode` 是否恒为 blocks、host `fps` 是否 ≤6；实现后应能进 video。

---

### 3.5【P1｜现场已证实症状，根因待实测】视频通道：同步 ffmpeg + IDR 重启 + 单槽邮箱，现场 18.2fps

**证据**
- `crates/lrc-video/src/ffmpeg.rs:1009-1042`：`encode()` 写整帧 → `read_burst()` 阻塞等 AU；1 进 1 出，没有流水线。
- `ffmpeg.rs:1012-1015`：`request_keyframe()` 的实现是**关掉 ffmpeg 再重启**（约 300ms）。
- `crates/lrc-host/src/video.rs:231-245`：单槽邮箱，编码慢就覆盖丢帧（现场 `video_drop=164`）。
- 现场：`--video-max-fps 60`，video 模式 128 个采样中 85 个为 **18.2fps**；同会话块模式小变化段 37–40fps、大面积变化段 13–22fps。`video_kbps` 仅 0.5–1.4Mbps，远低于 4Mbps 目标，说明不是带宽不够。

**待归因的候选**（需要 per-stage 计时，不预设立场）：
1. ffmpeg BGRA→YUV420P 的 swscale + NVENC 在 5090 上本应 >100fps；但 GPU 现场利用率 96%（用户其他负载），NVENC/显存带宽可能被挤占。
2. 采集线程在 video 模式仍需全网格哈希（`lrc-host-linux.rs:2429`），且每帧整帧 8MB 拷贝 + alpha；但同样的工作在块模式能到 44/s，解释不了 18fps 的差额。
3. `shared.send` 持有 writer 锁、与 cursor 发送竞争；现场 cursor 消息 13–20/s，存在理论上的排队。
4. 18.2fps 稳定得不像负载抖动，更像某个固定等待；需要 `LRC_VIDEO_DEBUG=1`（打印"写帧→首个 AU"耗时）和 video 模式 `enc_us_max` 才能定论。

**修复**
1. 视频模式加 per-stage 计时：`capture_ms`、`hash_ms`、`submit_ms`、`encode_ms`、`send_ms`，进 `--stats`。
2. 编码改**双缓冲/多帧流水线**：不要让采集线程等待编码线程；邮箱满时明确丢最新/最旧并计数。
3. IDR 不要重启 ffmpeg：优先用 `-force_key_frames`/编码器命令，或保持一个"预热"编码器；至少避免模式来回抖时反复重启。
4. 模式切换加**最小停留时间/冷却**（例如进入 video 后至少 2s 不退回），避免 1 秒内进出导致 300ms 重启 + 整帧重发。
5. 若 NVENC 在用户 GPU 负载下确实抢不到资源，提供 **libx264 软件回退**（当前 Linux 只试 `hevc_nvenc/h264_nvenc`，无回退，`lrc-host-linux.rs:1818-1821`）。

**验证**：同一 1080p60 内容，分别记录 blocks/video 的 host `sent_frames`、`video_fps`、`encode_ms`；目标 video ≥ 30fps、4Mbps、无 ffmpeg 重启尖峰。

---

### 3.6【P1｜已证实】Linux 把采集耗时算进每帧，30fps 目标实际约 27fps；60fps 约 44–49fps

**证据**
- `crates/lrc-linux/src/bin/lrc-host-linux.rs:2388/2409/2510/2631`：`grab_done = Instant::now()` 在采集**之后**，`next_grab_at = grab_done + frame_interval`（video 同理 `+ video_interval`）。
- 因此周期 = `采集耗时 + max(interval, 哈希+编码+发送)`；按 SHM 3.5ms 计：30fps 目标 = 1/(33.3+3.5) ≈ **27.2fps**；60fps 目标 ≈ **49.5fps**。
- 现场块模式 `idle + fps ≈ 41–49/s`，与 60fps 目标的公式一致。
- 每帧还有：全网格 510 块哈希（`lrc-host-linux.rs:2429`）、SHM 后整帧 `Vec` 拷贝 + 逐像素 alpha（`crates/lrc-linux/src/capture.rs:329-333`）、并行编码每帧现场 `scope.spawn` 16 个线程（`lrc-host-linux.rs:2053-2091`）、`send_batch` 单线程持写锁（同文件 `2602` 附近）。

**修复**
1. 节拍改为采集**前**取 `t_cap`（与 Windows `session.rs:2796` 一致），或 `next_grab_at += interval` 固定节拍。
2. SHM 零拷贝（直接在共享内存上做哈希/编码，或至少 alpha 只在客户端做）。X11 的 X 通道 BGRX 第 4 字节本来无意义，客户端纹理也不需要每帧 alpha=255 的逐像素写。
3. 常驻编码线程池，避免每帧 spawn/join。
4. 发送与编码解耦（一帧编码完立即入发送队列，不阻塞采集）。

**验证**：`--fps 60` 固定内容下 `idle + fps` 应从 44 提升到 ≥55；`enc_us_max` 与 `capture_ms` 分开可见。

---

### 3.7【P1｜已证实】主控端：单线程整帧解码 + FULL 帧整屏重建 + 视频软解占住收包线程

**证据**
- `crates/lrc-client/src/net.rs:1054-1092`：收包线程内 `for` 逐块 `decode_block`；每块 `let mut data = vec![0u8; need]`（`1065`），无并行、无按 seq 丢旧帧。
- `crates/lrc-client/src/window.rs:442-461`：8ms 定时器 drain `pending`；`window.rs:768-790`：FULL 帧会重建 8.29MB `clean` 并产生全屏 damage，和块 damage 叠加成双份上传。
- `net.rs:943`：视频模式在**收包线程**同步 `FfmpegDecoder::decode`（`-threads 1` 软解，`ffmpeg.rs:143-145`）；1080p 一帧约 8.29MB，超时 400ms。
- `lrc-render/src/lib.rs:369-373`：`Present(1)` vsync；`BufferCount=2`、`DISCARD`（`162-166`）。

**影响**：常规差分块（20–50 块/帧）不是瓶颈；但全屏变化/视频/切分辨率时，单线程解码 + 整屏重建 + vsync 会放大卡顿。现场 client 没有解码/呈现告警，说明当前低帧主要不是它造成的，但它是"切视频后不流畅"的放大器。

**修复**
1. 块解码放工作线程（按行/块切分），收包线程只解协议、入有界队列；渲染只取最新 seq，旧帧丢弃。
2. 复用块缓冲（按 64×64 上限池化），去掉每块 `vec![0;need]`。
3. FULL 帧只重建一次；避免"清 8.29MB + 全屏 upload"与块 damage 重复。
4. 视频软解移到独立解码线程；有条件优先硬解；`VideoAck` 与 `FrameAck` 分离并提频（见 §3.2）。

**验证**：release 下压测 510 块/帧，统计 `decode_ms`、`pending` 深度、`present_ms`；目标解码 <10ms、呈现 <5ms。

---

### 3.8【P1｜历史日志已证实】TCP over SSH 隧道：host 持锁阻塞写 + 1Hz ack，高 RTT 下明显更差

**证据**
- `crates/lrc-host/src/session.rs:366-376`：`send_batch` 持 `Mutex<LinkWriter>` 逐条 `send`；视频/音频线程同样共享这把锁。
- `session.rs:282-314`：host 的 RTT 代理只在视频模式 `note_send` 时更新，块模式 RTT 恒 0，自适应在 TCP 下基本失效。
- 历史 `captures/rd-client.out`（TCP/SSH 隧道，RTT≈100–150ms）：低值段 1–3fps；最长连续 **15 行 ≥20fps**（其中 8 行 ≥27fps），峰值 **45fps/9.8Mbps**；`captures/fps-client.out` 有 867/1761 秒是纯 idle（0fps、<1kbps）。
- 同样内容的 `rd2-client.out`（direct_udp，RTT 10–35ms）：最长连续 **16 行 ≥20fps**（15 行 ≥25fps），峰值 **61fps/12.1Mbps**。

**影响**：企业网/SSH 隧道场景下，TCP 的队头阻塞 + 1Hz ack + 写锁会把"低带宽"放大成"低帧率"；但日志里的平均 fps 被 idle 拉低，不能直接用均值下结论（见 §3.9）。

**修复**：TCP 写线程化（client 已有 mpsc 单写线程，host 没有）；ack 提频；必要时把块帧拆小并限制单帧字节；高 RTT 时优先 UDP/relay 或直接提示用户。

**验证**：`scripts/verify-p2p.ps1` + `tc netem`/udp-proxy 注入 100ms RTT，比较 ack 1s vs 100ms；期望 TCP 段 active fps 从个位数升到 ≥20。

---

### 3.9【P2｜已证实】统计口径会误导排查

| 字段 | 实际含义 | 问题 |
|---|---|---|
| host `fps` | 每秒**发出**的块帧/视频 AU 数 | 静止/无变化时天然 0–3；不是显示帧率 |
| client `fps` | 每秒收到的 `VideoFrame` **消息**数（`net.rs:1090-1092`） | 大帧按 32KB 分片，一条帧会算多条；视频模式不增（看 `video_fps`） |
| client `lat_ms` | `GetTickCount64` 低 32 位相减（`state.rs:87-90`、`net.rs:961-965`） | 跨机 = 两台开机时长差 mod 2³²；历史日志里 3,505,841,432ms≈40.6 天，不是网络延迟 |
| host `rtt_ms` | 仅视频帧 `note_send` 后用 ack 反推（`session.rs:282-314`） | 块模式恒 0；不是链路 RTT |
| host `dropped` | 应用层流控丢帧（`session.rs:2534`） | 不含视频编码邮箱丢帧（`video_drop` 单独在 Linux stats） |
| client `recv_kbps` | 所有消息 payload（不含 4B 前缀） | 健康 |

**建议**：增加 `capture_fps`（采集循环）、`sent_fps`（逻辑帧）、`present_fps`（客户端呈现）、`encode_ms`、`decode_ms`、`present_ms`、`fps_capped_by`；`lat_ms` 只在同机或时钟校准后展示；`fps` 明确改名/注释。否则"远程桌面帧率低"无法从 stats 归因。

---

### 3.10【P2｜环境相关】如果被控机本身在 RDP 会话里：DXGI 可能没有帧

**证据**
- `crates/lrc-host/src/session.rs:971-973`：采集器固定 `timeout_ms = 0`（非阻塞）。
- `crates/lrc-capture/src/lib.rs`：GDI `BitBlt` 只用于**首帧全零**兜底（`sample_is_blank` + `try_gdi_fill_buf`），不是持续采集路径；`docs/DESIGN.md:131` 也把 GDI 定位为"老系统/远程桌面嵌套"兜底。
- 锁屏/UAC 走 `suspend::park`（每秒重试），不会持续出帧。

**影响**：如果 `lrc-host` 运行在 Windows RDP 会话、或物理会话已断开/最小化，DXGI Desktop Duplication 可能返回 `ACCESS_LOST` 或长时间 `WAIT_TIMEOUT`；host 会挂起/空转，用户看到的是"帧率 0 或极低"，不是链路问题。当前没有 RDP 感知/持续 GDI 回退。

**建议**：启动时检测会话类型（`ProcessIdToSessionId`/`WTSGetActiveConsoleSessionId`），在日志和 `--stats` 里打 `session=console|rdp`；RDP 下提供持续 GDI/PrintWindow 回退或明确提示"请在被控机本地会话运行 host"。

**注意**：如果**主控端**本身是通过 RDP 查看的，最终呈现还会再经一层 RDP 编码，可能额外限到 15–30fps；排查时应在本机物理屏对比，排除"套娃 RDP"。

---

### 3.11【P2｜现场发现，待确认】同一日志里两条 stats 交错，提示旧会话未及时退出

**现象**：`~/lrc/host-debug.log` 在 21:20–21:22 的同一 `t=` 区间同时出现 `path=relay_udp`（当前 Windows client）和 `path=direct_udp`（另一条旧会话，起止未确认）两套 stats 行；两条都带 `--stats` 的完整字段，且 `direct_udp` 一侧长期 `fps=0 / idle≈42`。

**影响**：如果旧会话的采集线程在客户端断开后没有立即退出，会同时存在两份采集/差分（浪费 CPU，现场 Xorg 6.7%）；日志也无法按 `t=` 唯一归因。这与"帧率低"可能无关，但会污染排查数据。

**验证/修复**：会话结束路径逐线程打点（capture/reader/writer/encoder），确认 `stop()` 后所有线程 join；stats 行加 `session=<id>`；现场用 `ps -L -o tid,comm` 对照线程数。

---

## 4. 修复优先级与验收

| 优先级 | 改动 | 预期收益 | 验收指标 |
|---|---|---|---|
| **P0（先做）** | client `FrameAck` 提到 50–100ms；host 流控改用 UDP 在途窗口；丢帧不全量重扫 | 全屏块从 ~6fps 提升到 ≥25fps（本机回环） | `dropped=0`、`scan_all` 次数下降、`sent_frames` ≥25 |
| **P0** | Windows 移植 Linux 并行块编码 + 常驻线程池 | 510 块从 174ms → <20ms | `lrc-bench` full/video ≥50fps；host `encode_ms` <20 |
| **P0** | Linux 节拍改 `t_cap + interval`；常驻线程池；SHM 零拷贝/去 alpha 扫描 | 30fps 目标 27→30；60fps 目标 44→≥55 | `idle+fps` ≥28（30fps 配置）/ ≥55（60fps 配置） |
| **P1** | 视频链路加 per-stage 计时、双缓冲、避免 IDR 重启 ffmpeg、模式冷却 | video 18.2fps → ≥30fps；切换不再 300ms 冻结 | `video_fps≥30`、`encode_ms<15`、无重启尖峰 |
| **P1** | 窗口模式按视口建视频编码器 | 窗口播视频从 ≤6fps → ≥25fps | 窗口 1080p `mode=video`、`fps≥25` |
| **P1** | client 解码线程 + 缓冲复用；FULL 帧只重建一次 | 全屏/视频卡顿减少 | `decode_ms<10`、`present_ms<5`、`pending` 不积压 |
| **P2** | stats 口径修复 + `fps_capped_by` + RDP 会话标记 | 可归因、少误报 | 日志能直接回答"是谁限的" |
| **P2** | TCP host 写线程化；高 RTT 提示 | 隧道场景低值段 → ≥20fps | 100ms RTT 下 active fps ≥20 |

---

## 5. 复现与测量手册

### 5.1 现场（Linux 被控）

```bash
# 推荐先开视频调试与统计
LRC_VIDEO_DEBUG=1 LRC_ENCODE_THREADS=16 \
  ~/lrc/bin/lrc-host-linux.real --password 1234 --display :1 --monitor DP-1 \
  --fps 60 --video auto --video-max-fps 60 --video-bitrate 4000000 --stats

# 看每秒 stats
grep '^t=' ~/lrc/host-debug.log | tail -30
```

> 注意：这会在 7800 端口起一个新的 host；先停掉面板/现有服务或换端口，避免与当前会话冲突。

关注：`fps`、`idle_frames`、`dropped`、`mode`、`video_fps`、`video_drop`、`enc_us_max`、`udp_rtt`、`udp_loss`。判断"是不是没帧"看 `fps + idle_frames`；判断"是不是编码慢"看 `enc_us_max`；判断"是不是视频慢"需要 `LRC_VIDEO_DEBUG` 的"写帧→首个 AU"耗时。

### 5.2 桌面（Windows）

```powershell
target\release\capture-probe.exe --display 0 --seconds 3 --timeout 0
cargo run --release -p lrc-bench -- --frames 120
scripts\verify-e2e-v2.ps1 -HostDisplay 0 -ObserveSeconds 8
```

`lrc-bench` 的 full/video 两行直接给出块编码 fps；`capture-probe` 给出采集/dirty rect/哈希耗时。

### 5.3 建议新增的压测（本次未执行，避免打断当前会话）

1. **ack A/B**：固定 510 块/帧，client 分别 1s/100ms 发 `FrameAck`，记录 host `sent_frames`、`dropped`、`scan_all`。
2. **视频 A/B**：同一 1080p60 内容，记录 `mode=blocks` 与 `mode=video` 的 host `fps`/`video_fps`/`video_kbps`/`encode_ms`；开/关 `LRC_VIDEO_DEBUG`。
3. **Linux 节拍**：`--fps 30/60` 下固定内容，记录 `idle_frames + fps`，验证 §3.6 的公式。
4. **窗口模式**：1080p 窗口播视频，观察是否恒为 blocks、`fps` 上限。

---

## 6. 附录：历史日志怎么读

| 文件 | 场景 | 关键结论 |
|---|---|---|
| `captures/fps-client.out` | TCP/SSH 隧道，1920×1080 | 1761 行中大量 0fps/≤1kbps（静止）；active 段也只有个位数，峰值 39fps |
| `captures/rd-client.out` | TCP/SSH 隧道（RTT≈100–150ms） | 641 行中 254 行 0fps；最长连续 15 行 ≥20fps（8 行 ≥27），峰值 45fps/9.8Mbps |
| `captures/rd2-client.out` | direct_udp（RTT 10–35ms） | 最长连续 16 行 ≥20fps（15 行 ≥25），峰值 61fps/12.1Mbps；末段 8–10fps/1.6–1.9Mbps 是其中一小段 |
| `captures/motion-client.out`、`single-client.out` | 早期测试 | 低值多为 idle；不能把整段平均 fps 当"故障帧率" |

**结论**：历史日志不能证明"客户端/链路只能 8–10fps"；它们证明的是"低值段多为静止，高值段可以到 27–61fps"。本次现场（yanfa2，60fps 配置）才给出了"video 模式 18.2fps"的连续异常，值得作为下一步 profile 的入口。

### 6.1 未验证/风险

- 18.2fps 的 55ms/帧没有逐段计时，§3.5 的候选原因都未定论；不要据此直接改 ffmpeg 参数。
- 现场 GPU 利用率 96%（用户其他任务），NVENC 实际可用算力未隔离测量。
- `video_drop=164` 只说明编码邮箱丢过帧，不说明丢在哪一帧；`--stats` 没有 video 编码耗时。
- 本报告没有跑 release 微基准/长跑；所有"理论 fps"都标了公式，不是实测。

---

*审查人：DSH（lead），2026-12-10。只读审查，未修改代码；现场数据来自 yanfa2 `~/lrc/host-debug.log` 的 `--stats` 行与 `lrc-client` 窗口尺寸确认。*

> 行业技术路线与 lrc 演进建议见 [REMOTE-DESKTOP-TECH-SURVEY.md](</D:/lrc/docs/REMOTE-DESKTOP-TECH-SURVEY.md>)。
