# 协议测试向量（conformance）

> 目标：三端（Rust / Kotlin / ArkTS）对同一组字节做 decode/encode 与 HMAC，断言完全一致。
> 本目录是**唯一事实来源**：改线格式必须先改这里，再改实现（见 spec/DEVELOPMENT-GUIDE.md §6）。

## 格式

每个 JSON 文件是一个数组（也允许单个对象，兼容旧文件）：

    {
      "name": "window_list-one",        // 唯一名字：三端报错时用它定位
      "kind": "message",                // message | datagram | invalid_datagram | fec_recovery | hmac | invalid（默认 message）
      "message": "window_list",         // kind=message 时必须：消息名（见 §消息名）
      "direction": "H2C",               // 可选：C2H / H2C
      "hex": "3301...",                 // 完整 payload（首字节为消息类型）
      "fields": { ... },                // 可选：解码后的关键字段（语义断言）
      "notes": "解释字段/边界"
    }

- `hex` 是完整 payload（首字节为消息类型）。
- `kind=invalid` 时 `hex` 是**必须被拒绝**的非法载荷（解码器不能 panic，也不能接受）。
- `kind=hmac` 的字段见下节。
- `fields` 的键与 lrc-proto 结构体字段同名（`max_fps`、`origin_x`、`w/h` 等）。
- `kind=datagram`/`invalid_datagram`/`fec_recovery` 见下面三节。

### 数据报向量（kind=datagram）

`hex` 是**完整数据报**（首字节即 kind；relay 向量首字节是 0x10/0x90 信封），`datagram`
指明期望的分流结果：

- `media_video` / `media_patch`：MediaPacket(0x81/0x82)；
- `fec`：FecPacket(0x83)；
- `feedback`：MediaFeedback(0x84)；
- `control`：CONTROL(0x80) + v1 可靠包（或直接 0x01..0x7F v1 包）；
- `relay_media` / `relay_control`：0x10/0x90 5B 信封，内层分别为媒体包/CONTROL。

校验器做 decode -> re-encode 逐字节一致、`datagram` 类型与 `fields` 关键字段
（`frame_id`、`frag_index`、`frag_count`、`frame_bytes`、`fec_m`、`base_frame_id`、
`media_id`、`flags` 等）。relay 向量还校验 `fields.tag`/`fields.inbound` 与内层分类，
并把内层重新编码结果与信封载荷逐字节比较。

### 非法数据报向量（kind=invalid_datagram）

`hex` 必须被 `classify_datagram` 判为 `Ignore`，或 `MediaPacket/FecPacket/MediaFeedback::decode`
报错；解码器不能 panic，也不能静默接受。

### FEC 恢复向量（kind=fec_recovery）

顶层字段：

    {
      "name": "fec-recovery-n6-m2-j0",
      "kind": "fec_recovery",
      "frame_hex": "....",          // 完整 AU 载荷（frame_bytes = hex 解码后长度）
      "frag_count": 6,              // 必须等于 ceil(frame_bytes / 1155)
      "fec_m": 2,
      "parity_index": 0,
      "missing_index": 2,
      "second_missing_index": 4,    // 可选；默认取同块另一片
      "block_members": [0, 2, 4],   // 可选：块映射断言
      "block_count": 3,             // 可选
      "parity_len": 1155,           // 可选
      "parity_hex": "...."          // 可选：重建 parity 逐字节比较
    }

校验器断言 `fec_parity_len`/`fec_block_members`、重建 parity、用块内已到分片调用
`fec_recover` 恢复 `missing_index` 且结果等于原片；再制造同块丢两片，断言无法恢复出原片。

## 消息名

`client_caps` / `host_caps` / `media_caps` / `keyframe_request` / `clock_sync` /
`content_hint` / `media_control` / `window_list` / `select_window` / `capture_rect` /
`frame_rate` / `client_hello` / `server_hello` / `auth_request` / `auth_result` /
`host_proof` / `session_hello` / `session_ended` / `video_frame` / `video_au` /
`audio_frame` / `cursor_pos` / `cursor_shape` / `video_ack` / `input_event` /
`text_commit` / `text_result` / `window_key` / `request_full` / `display_list` / `select_display` /
`clipboard` / `ping` / `pong`。

`text.json` 覆盖窗口单行提交、整桌面多行填写、中文和 emoji 的 UTF-8 长度、
无符号请求编号，以及成功、失焦和结果不确定的回执。
`window-key.json` 覆盖单窗回车、Ctrl+A、左方向键和 Ctrl+左方向键，以及高位窗口编号和请求编号上限。

## HMAC 向量

密码模式（`AuthRequest.mac = HMAC-SHA256(password, nonce_c || nonce_s)`）：

    {
      "name": "auth-password-hmac",
      "kind": "hmac",
      "mode": "password",
      "password": "correct horse battery staple",
      "nonce_c": "2222...",     // 16 字节 hex
      "nonce_s": "3333...",
      "mac": "...."             // 32 字节 hex
    }

账号模式（HostProof / Controller proof，转录见 PROTOCOL.md §2.2）：

    {
      "name": "account-host-proof",
      "kind": "hmac",
      "mode": "account",
      "role": "host",            // host | controller
      "secret": "abab...",       // 64 位十六进制
      "client_id": "1111...",
      "nonce_c": "2222...",
      "nonce_s": "3333...",
      "width": 1920,
      "height": 1080,
      "route": "direct_udp",     // direct_udp | relay_udp | tcp | ssh_tunnel
      "mac": "...."
    }

## 当前文件（Phase 0）

- `caps.json`：ClientCaps/HostCaps（basic / blocks-only / VIEW_ONLY / 全 0 交集 / 未知 bit）。
- `window.json`：WindowList（0/1/3 条、负坐标、中文/emoji、超长标题截断）、SelectWindow（0/哨兵/普通）、
  CaptureRect（负 origin、5 种 reason、16384 上限）、FrameRate（0/1/60/120/999）。
- `hmac.json`：密码模式 AuthRequest.mac、账号 HostProof/Controller proof、tunnel 路由。
- `invalid.json`：未知消息类型、空 payload、窗口标题非法 UTF-8、ClientCaps 载荷不足。

### v2 实时媒体（spec/REALTIME-MEDIA.md §13.1，Rust conformance 校验）

- `media.json`：MediaPacket 最小 1B/最大 1155B/分片边界（1156/2310/2311）、frame_id 回绕与上界、
  444+HDR flags、视频 KEY+ANCHOR、FEC_PROTECTED、EOS、补丁 base、relay 信封（媒体/控制）、
  非法包（frag_count 不符、补丁 base=0、视频 base≠0、ENCRYPTED、reserved≠0、超长载荷/数据报、
  截断、ANCHOR 无 KEY、frag_index/frame_bytes/fec_m 越界、payload_len 不符等）。
- `caps-v2.json`：MediaCaps 全 10 字段、全 0、保留位、边界（fec=50/fps=240/refresh=144、
  u16/u32 上限），以及 KeyframeRequest / ContentHint / MediaControl。
- `feedback.json`：MediaFeedback 全字段、负延迟梯度（含 i32::MIN）、loss=1000、fec_observed=50、
  recv_bytes=u64::MAX（该值超过 i64，JSON 里写成十进制字符串）、非法长度/kind/取值范围。
- `fec.json`：FEC 头 block_start=parity_index、块映射（j, j+m, ...）、短片 parity、最大 256 块、
  补丁 media_kind、单丢片恢复（全片/短尾片/多块偏移）与双丢片失败、非法 FEC 头。
- `clock.json`：ClockSync request/response 四时间戳、RTT/offset 计算、seq 回绕 0xFFFFFFFF。

PICO/Harmony 读取 `caps.json`、`window.json`、`hmac.json`、`invalid.json` 和 `text.json`。Harmony 另读取 `window-key.json`。
新增 5 个 v2 文件暂只由 Rust conformance 校验，`scripts/gen-vectors-ets.mjs` 不读取它们。

## 工具

    # Rust 校验器：decode -> re-encode 逐字节 + 字段 + HMAC + invalid
    cargo run -p lrc-conformance -- verify --dir spec/vectors

    # 重新生成向量（改协议后；生成器在 crates/lrc-conformance/src/main.rs）
    cargo run -p lrc-conformance -- gen --dir spec/vectors

    # Harmony 生成常量（三端共用同一批 JSON）
    node scripts/gen-vectors-ets.mjs

- PICO：apps/pico/app/src/test/.../ConformanceVectorsTest.kt 直接读本目录。
- Harmony：scripts/gen-vectors-ets.mjs 生成 entry/src/test/ConformanceVectors.ets
  （CI 的 vectors-sync 任务校验生成物无漂移）。
- 修改 hex 必须同时改 spec 和至少一个参考实现，禁止只手改客户端。
