# 协议测试向量（conformance）

> 目标：三端（Rust / Kotlin / ArkTS）对同一组字节做 decode/encode 与 HMAC，断言完全一致。
> 本目录是**唯一事实来源**：改线格式必须先改这里，再改实现（见 spec/DEVELOPMENT-GUIDE.md §6）。

## 格式

每个 JSON 文件是一个数组（也允许单个对象，兼容旧文件）：

    {
      "name": "window_list-one",        // 唯一名字：三端报错时用它定位
      "kind": "message",                // message | hmac | invalid（默认 message）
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

## 消息名

`client_caps` / `host_caps` / `window_list` / `select_window` / `capture_rect` / `frame_rate`
/ `client_hello` / `server_hello` / `auth_request` / `auth_result` / `host_proof` /
`session_hello` / `session_ended` / `video_frame` / `video_au` / `audio_frame` /
`cursor_pos` / `cursor_shape` / `video_ack` / `input_event` / `request_full` /
`display_list` / `select_display` / `ping` / `pong`。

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
