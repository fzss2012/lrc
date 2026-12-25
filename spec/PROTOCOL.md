# lrc 协议规范 v1（单仓版）

> 状态：2026-12-05。本文是线格式与行为契约；能力协商细节见 CAPABILITIES.md。
> 适用范围：Rust core / Windows & Linux desktop、PICO Kotlin、HarmonyOS ArkTS。
> **v2 目标态**：实时媒体管线（控制/媒体分离、不可靠媒体+FEC/CC、双模编码）见 [REALTIME-MEDIA.md](REALTIME-MEDIA.md)；本文仍描述 v1 现行线格式。

## 0. 约定

- 消息层字段一律小端。
- 可靠 UDP 分片/ACK/NACK 字段一律大端。
- 一个 UDP 数据报 = 一条消息；TCP 路径是 4 字节小端长度前缀 + 一条消息。
- 未识别消息类型必须丢弃并继续，不能断开连接。
- 字符串默认 UTF-8；窗口标题按字符边界截断。
- 当前 PROTO_VERSION = 2（v2 会话默认启用；老 host/协商异常时客户端降级 v1 重试一次）。

## 1. 消息表

| ID | 方向 | 名称 |
|---|---|---|
| 0x01 | C→H | ClientHello |
| 0x02 | H→C | ServerHello |
| 0x03 | C→H | AuthRequest |
| 0x04 | H→C | AuthResult |
| 0x05 | C→H | SessionHello（账号模式，带 route） |
| 0x06 | H→C | HostProof |
| 0x07 | H→C | SessionEnded |
| 0x08 | C→H | ClientCaps |
| 0x09 | H→C | HostCaps |
| 0x10 | H→C | VideoFrame |
| 0x11 | H→C | CursorShape |
| 0x12 | H→C | CursorPos |
| 0x13 | C→H | VideoAck |
| 0x14 | H→C | VideoAu |
| 0x15 | H→C | AudioFrame |
| 0x20 | C→H | InputEvent |
| 0x21 | C→H | TextCommit |
| 0x22 | H→C | TextResult |
| 0x23 | C→H | WindowKey |
| 0x30 | C→H | RequestFull |
| 0x31 | C→H | SelectDisplay |
| 0x32 | H→C | DisplayList |
| 0x33 | H→C | WindowList |
| 0x34 | C→H | SelectWindow |
| 0x35 | H→C | CaptureRect |
| 0x36 | C→H | FrameRate |
| 0x37 | 双向 | Clipboard |
| 0x40 | C→H | Ping |
| 0x41 | H→C | Pong |

### 1.1 v2 媒体消息（仅 PROTO_VERSION = 2 发送）

v2 会话的完整线格式、媒体数据报与状态机见 [REALTIME-MEDIA.md](REALTIME-MEDIA.md) §5；本节只列消息 ID，v1 对端按未知消息丢弃，不得改变 v1 语义。

| ID | 方向 | 名称 | 载荷 |
|---|---|---|---|
| 0x0A | 双向 | MediaCaps | 24B 固定头（features_ext/codec_mask_ext/尺寸/刷新率/flags/码率/FEC/fps） |
| 0x19 | C→H | KeyframeRequest | reason:u8 + base_frame_id:u32（5B） |
| 0x38 | 双向 | ClockSync | kind:u8 + reserved:u8 + seq:u32 + t0..t3:u64（38B） |
| 0x39 | C→H | ContentHint | display_hz/preferred_fps/max_decode_fps:u16 + flags:u8 + reserved（8B） |
| 0x3A | C→H | MediaControl | kind:u8 + value:u32（5B） |

媒体数据报不带消息类型，首字节是 kind：0x80 CONTROL（内层是 v1 可靠 UDP 包）、0x81 MEDIA_VIDEO、0x82 MEDIA_PATCH、0x83 MEDIA_FEC、0x84 MEDIA_FEEDBACK。0x01..0x7F 仍是 v1 可靠 UDP 命名空间；relay 路径先剥 0x10/0x90 + tag(4) 5B 信封再分流。媒体包不进入可靠窗口、不重传。

> v2 会话在 AuthResult(ok) 后切换 framing：TCP 控制 0x80|len|payload、媒体 kind|len|payload；UDP 控制包外层 0x80、媒体数据报首字节 kind；v1 阶段 A（ClientHello→AuthResult）仍用 v1 framing。
>
> 实现状态（2026-12-11）：Rust Windows host/client 已默认 v2 会话（MediaCaps/ContentHint、MediaPacket/FEC/补丁/feedback/ClockSync，TCP+UDP direct e2e 通过）；v1 兼容保留。窗口模式、Linux/PICO/Harmony 与硬件编码/采集/呈现仍按 §12 推进。

## 2. 握手

### 2.1 旧密码模式

    ClientHello  { version:u16, client_id:16B, nonce_c:16B }
    ServerHello  { version:u16, width:u32, height:u32, rotation:u16, nonce_s:16B }
    AuthRequest  { mac:32B }     // HMAC-SHA256(password, nonce_c || nonce_s)
    AuthResult   { ok:u8, reason:u8 }

reason：0 成功，1 密码错误，2 版本不匹配，3 限流，4 服务端环境暂不可用。

### 2.2 账号模式

    SessionHello { version:u16, client_id:16B, nonce_c:16B, route:u8 }
    ServerHello  { 同上 }
    HostProof    { proof:32B }
    AuthRequest  { mac:32B }
    AuthResult   { ok:u8, reason:u8 }

- route：0 direct_udp，1 relay_udp，2 tcp，3 ssh_tunnel。
- HostProof = HMAC-SHA256(secret, "LRC/session/v1/host" || encode(SessionHello) || encode(ServerHello))
- AuthRequest.mac = HMAC-SHA256(secret, "LRC/session/v1/controller" || 同上)
- secret 为目录下发的 64 位十六进制、仅本次会话有效。
- 账号模式下被控密码不参与握手。

### 2.3 能力协商

鉴权成功后客户端发 ClientCaps（0x08），被控端收到后回 HostCaps（0x09）。客户端 300ms 内未收到 HostCaps 则按 legacy 处理；老客户端不发 ClientCaps，新被控端按 legacy 默认值处理。详见 CAPABILITIES.md。

Caps 载荷固定 10 字节：

    u32 features
    u16 max_fps
    u16 max_block_size
    u8  codec_mask     // bit0 LOSSLESS, bit1 JPEG, bit2 RAW, bit3 H264, bit4 HEVC
    u8  audio_mask     // bit0 Opus

## 3. 画面

### 3.1 VideoFrame（0x10）

    seq:u32
    flags:u8        // bit0 FULL, bit1 KEY
    base_seq:u32
    block_size:u16
    blocks_x:u16
    blocks_y:u16
    count:u16
    count × { idx:u32, codec:u8, len:u32, data:lenB }

idx = y * blocks_x + x。codec：0 LOSSLESS（mode u8 + w u16 + h u16 + zstd），1 JPEG（0 u8 + w u16 + h u16 + jpeg），2 RAW BGRA。静止时不发帧。

### 3.2 VideoAu（0x14）

    ts_ms:u32
    seq:u32
    codec:u8      // 3 H264, 4 HEVC
    flags:u8      // bit0 keyframe
    data:blob

VideoFrame 与 VideoAu 互斥：同一时刻一条连接只跑一种模式。客户端必须支持两种并处理 host 切换。

### 3.3 AudioFrame（0x15）

    ts_ms:u32
    seq:u32
    flags:u8      // bit0 Opus, bit1 裸 PCM s16le
    sample_rate:u16
    channels:u8
    data:blob

默认 Opus 48k/2ch/20ms。静音时不发空帧。

### 3.4 VideoAck（0x13）

    seq:u32
    recv_bytes:u64

客户端每秒至少一次。服务端用于 RTT、在途字节和丢帧策略。v1 流控的 `recv_bytes` 按本会话完整消息的 payload 字节累计，包含消息类型，排除 4 字节长度前缀。重连时重新计数。

## 4. 光标与输入

CursorPos（0x12）：x:i16, y:i16, visible:u8。坐标是当前帧空间像素坐标。

CursorShape（0x11）：width:u16, height:u16, hotspot_x:i16, hotspot_y:i16, rgba:blob。长度必须 4*w*h；空表示隐藏。实际字节序为 BGRA。

InputEvent（0x20）：

    kind:u8
      0 MouseMove   { x:i32, y:i32 }
      1 MouseButton { button:u8, down:u8, x:i32, y:i32 }
      2 Wheel       { dx:i16, dy:i16, x:i32, y:i32 }
      3 Key         { scancode:u16, down:u8, extended:u8 }
      4 KeyUnicode  { codepoint:u32, down:u8 }

x/y 是当前视口局部坐标；被控端注入前加 origin。

### 4.1 整段输入和回执

    TextCommit { request_id:u32, window_id:u32, submit:u8, byte_len:u32, utf8[byte_len] }
    TextResult { request_id:u32, status:u8 }

两条消息走可靠有序控制通道。仅在双方均声明 `TEXT_COMMIT`（bit 10）、会话允许控制时使用。PICO 和 HarmonyOS 主控通过 v1 与 Windows 或 Linux X11 被控端协商，与 `CLIPBOARD` 独立。旧端可用原来的 `InputEvent.KeyUnicode`。

- 每会话的请求编号从 1 开始严格递增，不复用、不回绕。主机拒绝重复或倒序请求。主控同一时间最多有一份待确认草稿，只接受当前请求编号的回执。
- `window_id` 对应当前会话的窗口列表。主机只在已选目标与前台窗口一致时输入，切换中或最小化时拒绝。0 表示整桌面当前焦点，0xFFFFFFFF 非法。窗口校验不区分同一窗口内的不同编辑框。
- `submit=0` 仅填写。只有用户单独确认的非桌面单行内容可以使用 `submit=1` 追加回车。其他值非法。正文为 1 至 16384 字节的 UTF-8，不截断。禁止 ASCII 控制符和 DEL，仅填写时允许 LF、Tab。发送前将 CRLF 规范为 LF。帧长度、编码或标志非法时丢弃。
- 状态 0 表示主机已执行输入，1 表示目标或焦点变化，2 表示不可用，3 表示参数无效，4 表示结果不确定（含部分执行、重复请求）。成功不保证应用已经处理文字。PICO 和 HarmonyOS 等待 5 秒后保留草稿。超时或非零状态不得自动重试或降级重发。
- Windows 使用一批 UTF-16 SendInput 事件。Linux X11 由主机持有 CLIPBOARD、注入 Ctrl+V，收到目标应用取文请求才确认。显式回车还要等应用读走属性并复核焦点。会替换 Linux 剪贴板并抑制本次输入的同步回声。

### 4.2 单窗口按键及回执

    WindowKey { request_id:u32, window_id:u32, scancode:u16, flags:u8 }

每条消息表示按下并松开一次，含类型共 12 字节。v1 双方须同时支持 `WINDOW_KEY`（bit 11）、`WINDOW_MODE`、`KEYBOARD` 和 `TEXT_COMMIT`，且会话允许控制。消息走可靠有序控制通道。

- `request_id` 与 §4.1 的文本共用同一递增序列和 `TextResult` 回执。鸿蒙主控允许连续发送按键，最多等待 16 个按键回执。按编号匹配，5 秒超时视为结果不确定，不重发。
- `window_id` 为 1 至 0xFFFFFFFE 的会话窗口编号。扫描码使用 Set 1 的按下码，范围为 1 至 0x7F。标志 bit 0 表示 E0 扩展，bit 1 表示加左 Ctrl，其余位必须为 0。Ctrl 在主键之前按下，在主键之后松开。
- 主机核对已确认的采集目标与系统当前焦点。目标切换中、窗口最小化或焦点不符时拒绝。成功回执表示系统接受了按键，应用仍可能拦截快捷键。
- 协商本扩展后，普通 `InputEvent.Key`、`InputEvent.KeyUnicode` 只用于已确认的整桌面。未协商的旧客户端沿用原行为。鸿蒙主控在旧主机的单窗口模式下禁用无目标的按键和逐字输入，仍可使用已协商的整段填写。

## 5. 显示与窗口

DisplayList（0x32）：count:u8 + count × { index:u8, width:u32, height:u32, origin_x:i32, origin_y:i32, primary:u8 }。

SelectDisplay（0x31）：index:u8。

### 5.1 WindowList（0x33）

    count:u8        // 0..64
    count × {
      id:u32
      x:i32
      y:i32
      w:u32
      h:u32
      flags:u8      // bit0 聚焦 / bit1 最小化 / bit2 置顶 / bit3 跨显示器
      title_len:u16 // ≤120 字节
      title:u8[title_len]
    }

count=0 表示无可用窗口。标题按 UTF-8 字符边界截断。id=0 保留整桌面；id=0xFFFFFFFF 保留刷新哨兵。列表只发已鉴权连接，集合变化节流 ≥500ms。

### 5.2 SelectWindow（0x34）

    id:u32    // 0 回桌面；0xFFFFFFFF 刷新

未知 id 时被控端回 WindowList 刷新，保持当前视口不变。

### 5.3 CaptureRect（0x35）

    origin_x:i32
    origin_y:i32
    width:u32
    height:u32
    reason:u8   // 0 切换 / 1 移动 / 2 缩放 / 3 回桌面 / 4 其他

唯一会改变帧空间的消息。收到后客户端重建帧空间；被控端必须紧跟一帧 FULL；客户端再发 RequestFull 兜底。非法视口（0 或 >16384）忽略。移动/缩放节流 ≤10 次/秒。

鸿蒙主控一次只等待一个选窗请求，重选已确认目标时不发请求。选择窗口时等原因 0，返回桌面时等原因 3。中途收到旧窗口关闭、移动或缩放的通知只更新画面，不确认新窗口。由于 v1 的 CaptureRect 没有请求编号，等待超过 3 秒后暂停输入，直至主动返回桌面并得到确认或重新连接。

### 5.4 FrameRate（0x36）

    fps:u16    // 1..120；0 按 1，999 按 120

客户端会话建立后发一次；对端可忽略，按自身 --fps/--video-max-fps 钳制。

### 5.5 对端契约 C1–C7

| 编号 | 必须满足 |
|---|---|
| C1 | 鉴权后 1 秒内发 WindowList；否则客户端认为不支持 |
| C2 | 视口变更先发 CaptureRect、紧跟 FULL，顺序不可颠倒 |
| C3 | 帧内块坐标以 viewport 左上角为原点 |
| C4 | 输入注入前加 origin 偏移 |
| C5 | 窗口关闭/最小化时切回桌面或暂停并更新列表 |
| C6 | CaptureRect 节流 ≤10 次/秒 |
| C7 | 列表 id 在会话内稳定 |

> 2026-12-05（Phase 0）：Windows lrc-host 已实现 C1–C7（W-A 裁剪式，见 crates/lrc-host/src/window.rs），
> 并用真实桌面联调验证（scripts/verify-window-host.ps1：新客户端 17 项 + 老客户端兼容 5 项）。
> PICO/Harmony 客户端侧窗口 UI 已实现，真机联调待做。
> 引入 FEATURE_WINDOW_MODE 后，C1 的 1 秒探测只保留给老端兼容；新端以 HostCaps 的 WINDOW_MODE 为准。
>
> 2026-12-06（Linux）：`lrc-linux` 被控端/主控端补齐 C1–C7（X11 EWMH 枚举 + 裁剪式视口），
> 两端在 CAPABILITIES 中声明 WINDOW_MODE；窗口模式仍只用块模式。
> 纯逻辑（注册表/视口/节流）抽到 `crates/lrc-window`，Windows 与 Linux 共用。
>
> 实现要点：视口切换先发 CAPTURE_RECT，然后用 GDI 同步抓一帧新视口补 FULL（不依赖 DXGI
> 在静止桌面是否有新帧）；窗口模式 v1 只用块模式（VideoAu 是整帧语义，没有 viewport）。

## 6. 控制

RequestFull（0x30）：无字段，视口重建/解码异常时发送。

### 5.6 Clipboard（0x37，双向）

     kind:u8, length:u32, text:[length]B（UTF-8）

| kind | 含义 |
|---|---|
| 0 (SET) | 把 `text` 写进自己的剪贴板（发送方的剪贴板内容） |
| 1 (REQUEST) | 请求对端当前剪贴板；`length` 必须为 0，对端回 SET |

约束：

- 只有双方 `Caps.features` 都置了 CLIPBOARD（bit 7）才允许发送；未声明的对端按旧行为忽略本消息。
- 单次文本上限 256 KiB（`MAX_CLIPBOARD`）；超过则截断到合法 UTF-8 边界后发送。
- **回声抑制**：收到 SET 后写入本机剪贴板，不得因为这次写入而再回发同一条文本；
  实现上比较“上次见到的文本”，相同即丢弃。
- 空文本（`length=0` 且 `kind=SET`）表示清空剪贴板，接收方可忽略。

Ping（0x40）/Pong（0x41）：ts_ms:u64。客户端每秒 Ping；Pong 原样回显；客户端算 RTT。

## 7. 可靠 UDP 与 relay

数据分片（大端）：0x01 | conn_id:i32 | seq:u32 | frag:u16 | fcnt:u16 | len:u16 | payload。头 15B，MTU 1200，fcnt ≤8192，inflight 32 条/256KB，RTO 200–1000ms，1s 保活，6s 死链。

ACK/NACK 的头部字段、窗口位图和缺片列表见 apps/pico/docs/p2p-transport-spec.md §6（该文档的 UDP 状态机部分仍有效；路径策略部分已过时）；实现以 crates/lrc-udp 为准。

relay 媒体信封：出站 0x10 | dst_tag:u32；入站 0x90 | src_tag:u32。5B 头，dst_tag=0 表示同房间。媒体载荷不加密。

relay 信令（小端）：REGISTER 0x01，REGISTER_OK 0x81，CONNECT 0x02，CONNECT_OK 0x82，PEER_WANTS 0x83，ROOM_EMPTY 0x84，KEEPALIVE 0x03。AddrPort = ver:u8 | port:u16 | addr:16B。打洞双方同时发 1 字节 0xFF，2s 预算，失败降级 relay。

## 8. 目录 HTTP

POST {endpoint}/v1/{action}，body 为 a=b&c=d（RFC3986 百分号编码）；响应是制表符分隔、逐字段百分号编码的文本行，不是 JSON。动作：login / heartbeat / allocate / incoming / active / disconnected / end / offline / rename / logout。

allocate 返回 10 字段 Grant：id、secret、controllerId、targetId、targetName、signal、room、tcp、tunnel、ttl。设备状态：available / preparing / disabled / busy / offline。心跳 10s，连续 30s 未收到判离线。

## 9. 版本与兼容规则

- 同一版本只做向后兼容追加：新消息、新可选字段、未知消息忽略。
- 破坏性变更必须升 PROTO_VERSION。
- 能力用 caps 协商，不用时序探测。
- 消息 ID 只增不改，废弃 ID 不复用。
- 协议变更 DoD：lrc-proto 类型/编解码/单测 + 本文 + vectors + Rust 参考实现 + 至少一个客户端互操作。

## 10. 安全边界

目录走 HTTPS；token 只放在 TLS 请求体，不写日志。会话用目录下发的短期 secret 做双向 HMAC。当前 relay 媒体是明文 UDP，HMAC 只做身份认证，不做媒体加密；自用/可信 VPS 可接受，对外发布前需补加密。

## 11. 测试向量

见 spec/vectors/README.md。Phase 0 已落地 caps + 窗口 + HMAC + 非法输入四组向量，
并由 crates/lrc-conformance 校验 decode→re-encode 逐字节一致、字段语义、HMAC 与非法输入拒绝；
PICO（Kotlin 测试直接读文件）与 Harmony（生成常量 + 单测）读同一批 JSON。

仍待补：每条消息最小/最大/非法长度、UDP 分片/ACK/NACK/relay 信封、目录请求响应。
