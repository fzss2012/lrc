# P2P 传输层规范（v1）

> **2026-12-05 变更（direct-only）**：本仓库已按需求移除 `relay_udp` 与 `tcp`，只保留
> `direct_udp`。下文的路径阶梯/降级、relay 媒体信封、TCP 兜底及各路径验收条目均已废止，
> 仅作历史设计参考；信令（REGISTER / CONNECT / PEER_WANTS / KEEPALIVE）与打洞仍然有效。
> 当前实现以 `app/src/main/java/com/example/lrcdesktop/p3c9f2a17/net/PathSelector.kt`、
> `UdpLink.kt`、`UdpWire.kt` 为准。

| 项 | 值 |
| --- | --- |
| 文档状态 | DRAFT（待实现验证） |
| 适用仓库 | Y:\pico-desktop |
| 适用包名 | com.example.lrcdesktop.p3c9f2a17 |
| 协议版本 | 1（`ClientHello.version = 1`，本规范**不修改**握手与消息层） |
| 日期 | 2026-12-04 |
| 读者 | 实现本仓库传输层的开发者、联调测试 |
| 配套文档 | [窗口模式规范](window-mode-spec.md)（帧空间、CAPTURE_RECT、60 fps 目标） |

---

## 0. 摘要

**当前实现（2026-12-05 起）只保留 P2P 直连（`direct_udp`）**：信令经 relay 交换地址，双方打洞成功后媒体直接 UDP 互发；打洞失败即连接失败，不再有 `relay_udp`/`tcp` 兜底。下面 §2 起的多路径设计为历史版本，仅作参考。

当前交付形态：

1. 一个与底层无关的 `Link` 抽象，会话层（握手、收流、输入）只认 `direct_udp`；
2. 一套可靠有序的 UDP 传输（分片、ACK/NACK、超时重传、保活、死链判定）；
3. 一套基于房间的信令与打洞流程（REGISTER / CONNECT / PEER_WANTS / 0xFF PUNCH）；
4. 建链只做 direct：`PathSelector` 解析信令 → 打洞 → `UdpLink`，失败抛 `LinkException`。

**非目标（本版明确不做）**：ICE-lite / 多候选地址探测、传输层加密、QUIC、多路复用、音频通道、IPv6-only 网络专项优化。

---

## 1. 背景与问题

现状（见 [LrcSession.kt](app/src/main/java/com/example/lrcdesktop/p3c9f2a17/net/LrcSession.kt)）：

- 连接方式写死为 `java.net.Socket`，`connect(..., 6000)` 后直接读长度前缀帧；
- UDP、信令、打洞、中继四类代码在本仓库**一处都没有**；
- 因此被控端若以“仅 UDP”方式暴露服务，本客户端完全无法连接；跨 NAT / 跨运营商使用时只能依赖外部隧道。

要解决的问题：在不引入第三方网络库、不改变现有消息协议的前提下，让 PICO 客户端能在家庭 NAT 后与被控端**点对点**通信，失败时自动降级到中继，再失败回退 TCP。

---

## 2. 路径定义

| 路径名（进日志与 UI） | 含义 | 建立方式 |
| --- | --- | --- |
| `direct_udp` | 双方 NAT 打洞成功，UDP 直发 | 信令交换公网地址 + 双向 0xFF 探测 |
| `relay_udp` | 打洞失败，UDP 包经中继转发 | 信令拿到中继地址，每个 UDP 包外加 5 字节信封 |
| `tcp` | 传统 TCP 直连 | 现有 `Socket.connect` |

优先级：`direct_udp` > `relay_udp` > `tcp`。

---

## 3. 总体架构

### 3.1 分层

    ┌──────────────────────────────────────────────┐
    │ 会话层  LrcSession（握手/收流/输入/Ack）     │
    ├──────────────────────────────────────────────┤
    │ Link 抽象  sendMessage / readMessage / close │
    ├───────────────┬──────────────┬───────────────┤
    │ TcpLink       │ UdpLink      │ RelayClient   │
    │ 长度前缀帧    │ 可靠 UDP     │ 信令 + 打洞   │
    └───────────────┴──────────────┴───────────────┘

三个新增组件：

| 组件 | 职责 | 规模预估 |
| --- | --- | --- |
| `Link` + `TcpLink` | 消息边界抽象；TCP 侧保持 4 字节小端长度前缀 | ~120 行 |
| `UdpLink` | 可靠有序 UDP：分片、ACK/NACK、RTO、保活、死链 | ~900 行 |
| `RelayClient` | 登记/连接房间、交换地址、打洞、返回已建链路 | ~320 行 |
| `PathSelector` | 阶梯尝试、超时预算、路径记忆、降级日志 | ~180 行 |

### 3.2 数据流

        下行（对端 → 界面）
          Link.readMessage() → LrcSession.readLoop → ScreenBuffer 解码
          → Bitmap.setPixels → Compose drawBehind 重绘

        上行（界面 → 对端）
          指针/按钮 → LrcSession.sendInput() → Link.sendMessage()
          → TcpLink / UdpLink → 网络

### 3.3 线程模型（Android 侧）

本项目未直接依赖 kotlinx-coroutines，沿用现有的 Thread + Handler 风格（不新增异步框架）。

| 线程 | 数量 | 职责 |
| --- | --- | --- |
| `lrc-session` | 1 | 握手 + 收流循环（现有线程，改为从 Link 读） |
| `udp-driver` | 1（仅 UDP 路径） | 非阻塞收发、定时器（PING/ACK/NACK/RTO）、死链判定 |
| UI 线程 | 1 | `Bitmap.setPixels`、Compose 重绘（不变） |

约束：

- `UdpLink.sendMessage()` 必须**线程安全**（UI 线程发输入、驱动线程发 ACK 会并发）；内部用一把锁保护发送队列即可；
- 驱动线程**不得**做解码或分配大对象；完整消息投递到 `ArrayBlockingQueue` 由会话线程取走；
- `close()` 必须能打断阻塞中的 `readMessage`（投递哨兵消息 + `selector.wakeup()`）；
- 驱动线程空闲时阻塞在 `Selector.select(timeout)`，**禁止** 1ms 忙轮询（电量与 CPU 成本）。

---

## 4. Link 层语义

### 4.1 帧边界（最容易写错的一处）

| 传输 | 一条消息的表示 |
| --- | --- |
| TCP | `[u32 小端长度 N][N 字节消息体]`，与现状一致 |
| UDP | **一个 UDP 数据报 = 一条完整消息**，消息体**没有** 4 字节长度前缀 |

> 原因：UDP 本身保留消息边界，长度前缀会与上层语义重复，且会让每个数据报白白多 4 字节。实现时必须让 `TcpLink` 负责剥/加前缀，`UdpLink` 直接透传消息体，会话层永远只见“消息”。

### 4.2 容量

| 约束 | TCP | UDP |
| --- | --- | --- |
| 单条消息上限 | 32 MiB | **8 MiB** |
| 备注 | 现有实现上限 | 由分片上限 8192 × 1200 B 决定 |

窗口模式（见配套文档）下帧空间收敛到单个窗口，单帧显著变小（1280×720 约 240 块，整屏 1080p 约 510 块），8 MiB 上限不再是约束；代价是帧率提高后**每秒消息数变多**，UDP 的在途窗口需要按第 6.6 节的参数复核。

### 4.3 错误模型

    interface Link : Closeable {
        val path: Path
        fun sendMessage(payload: ByteArray)         // 入队即返回；不保证已出网（UDP）
        fun readMessage(timeoutMs: Int): ByteArray? // null = 超时；死链抛 LinkDeadException
        fun stats(): LinkStats?                     // UDP 路径返回链路质量，TCP 返回 null
    }

| 异常 | 触发条件 | 会话层处理 |
| --- | --- | --- |
| `LinkDeadException` | UDP 连续 6 秒未收到对端任何包；TCP EOF / 读超时 | 断开并回连接页，展示原因 |
| `IOException` | socket 绑定/发送失败等 | 同上 |

读超时是**正常现象**（对端一时没画面），必须返回 null，不能当断链。这条区分是 P0：返回错会让重连逻辑误判。

---

## 5. 可靠 UDP 线格式（大端）

**字节序：本层全部使用大端（网络序）**。这与握手/消息层（小端）不同，实现时不要混用。

### 5.1 常量

| 名称 | 值 | 说明 |
| --- | --- | --- |
| MTU_PAYLOAD | 1200 | 单片负载上限；加上 15 字节头 ≤ 1225，避免 IP 分片 |
| MAX_FRAGS | 8192 | 单条消息最多分片数 |
| MAX_MESSAGE | 8 MiB | 单条消息上限 |
| DATA_HDR | 15 | 数据分片头长度 |
| ACK_HDR | 20 | ACK 固定头长度（不含 NACK 清单） |
| CTRL_LEN | 9 | PING/PONG 长度 |
| RELAY_HDR | 5 | 中继信封头长度 |
| MAX_NACK | 64 | 单个 ACK 最多报告的缺失分片数 |

### 5.2 包类型

| 类型 | 名称 | 方向 |
| --- | --- | --- |
| 0x01 | DATA | 双向 |
| 0x02 | ACK | 双向 |
| 0x03 | PING | 双向 |
| 0x04 | PONG | 双向 |
| 0x10 | RELAY_OUT | 本端 → 中继 |
| 0x90 | RELAY_IN | 中继 → 本端 |

### 5.3 数据分片（0x01）

    偏移  长度  字段
    0     1     type = 0x01
    1     4     conn_id    u32 大端，发送端自选，接收端不校验
    5     4     seq        u32 大端，消息序号；同一条消息的所有分片相同
    9     2     frag       u16 大端，本片下标（0 起）
    11    2     fcnt       u16 大端，总片数
    13    2     len        u16 大端，本片负载长度（1..1200）
    15    len   payload

接收端校验：`fcnt` ∈ [1, 8192]、`frag` < `fcnt`、包长 ≥ 15 + `len`；不满足直接丢弃，不回任何包。

### 5.4 ACK / NACK（0x02）

    偏移  长度       字段
    0     1          type = 0x02
    1     4          conn_id    u32 大端
    5     4          ack        u32 大端：下一个待交付的消息序号（< ack 的全部已收全）
    9     4          ack_bits   u32 大端：bit(31-i)=1 表示消息 ack+1+i 已收全（i=0..31）
    13    2          recv_wnd   u16 大端：本端缓冲中的乱序消息数（仅诊断，不参与流控）
    15    4          nack_seq   u32 大端：本条 NACK 针对的消息序号
    19    1          nack_cnt   u8：0..64
    20    2*nack_cnt 缺失分片下标，u16 大端

语义要点：

- `ack` 是**累积确认**，表示“序号小于 ack 的消息全部已完整收到”；
- `ack_bits` 是 32 位滑窗，用于让发送端提前释放“乱序但已收全”的消息；
- 一条 ACK 包可以同时携带“累积确认 + 一条消息的缺失分片清单”；
- `nack_cnt = 0` 时包长必须恰好 20 字节。

### 5.5 PING / PONG（0x03 / 0x04）

    偏移  长度  字段
    0     1     type（0x03 或 0x04）
    1     4     conn_id  u32 大端
    5     4     nonce    u32 大端

收到 PING 必须立即回 PONG（原样回传 nonce）。收到与最近一次 PING 相同 nonce 的 PONG 时，用 PING 发出时刻计算 RTT 样本。

### 5.6 中继信封

    出站（发往中继）：[0x10][dst_tag u32 大端][内层完整包]
    入站（来自中继）：[0x90][src_tag u32 大端][内层完整包]

- 收到首字节为 0x90 且长度 ≥ 5 的包，先剥掉 5 字节信封再按普通包处理；
- 剥壳后长度 < 9 的包一律丢弃（打洞探测包只有一个 0xFF 字节，就是靠这条丢掉的）；
- `dst_tag = 0` 表示“由中继按房间转发给同房间另一端”，两个方向都填 0（双方都拿不到对方 tag）。

---

## 6. 可靠 UDP 算法

### 6.1 发送侧

`sendMessage(payload)`：

1. 拒绝空消息、超过 8 MiB、分片数 > 8192 的消息；
2. 分配 `seq`（从 0 开始，u32 回绕），按 1200 字节切片预组好全部数据报（中继模式下此时就加信封）；
3. 放入 backlog；由 `pump()` 按窗口决定是否进入在途集合：
   - 窗口规则：在途消息数 < 32 **且** 在途字节 + 本条线字节 ≤ 256 KiB；
   - 例外：在途集合为空时**至少放行一条**，否则单条大消息会把自己卡死；
   - 窗口满时**不阻塞调用方**，留在 backlog 等 ACK 腾窗口；
4. 进入在途集合时记录 `first_sent`、`last_sent = now`、`rto = rtoFor()`，并把全部分片推入发送队列；
5. `flush()` 单轮最多发 4 个数据报（软限速，避免把对端 socket 缓冲打爆）。

`seq` 比较使用回绕安全比较：`(a - b) as Int < 0`。

### 6.2 接收侧

1. 按 `seq` 建立重组缓冲（记录总片数、已收片、`max_frag`、`first_seen`）；
2. 已交付过的 `seq`（`seq < expect_seq`）只回 ACK，不再入缓冲；
3. 每当收到数据，尝试从 `expect_seq` 开始连续交付完整消息；有推进时**立即**回 ACK（跳过限流），让对端马上释放窗口；
4. 组装完成后整条消息投递给会话线程，`expect_seq++`（回绕）。

### 6.3 ACK 限流

| 场景 | 间隔 |
| --- | --- |
| 有消息完成交付（强制） | 立即 |
| 普通 ACK | max(5 ms, SRTT / 8) |
| 同一消息的两次 NACK | max(20 ms, SRTT) |
| 首次允许 NACK | 距该消息第一片到达 ≥ max(1.5 × SRTT, 8 ms)；无 RTT 样本时用 100 ms |

NACK 只报 `max_frag` 之前的缺口（之后的片多半还在对端 backlog 里，报了就是纯放大）。整条消息 300 ms 没有新分片到达时，才把尾缺口也算上。

每轮 ACK 之后，额外轮转 3 条乱序未完成消息的缺口一并上报（否则它们只能等 RTO 全量重传）。

### 6.4 重传

| 触发 | 行为 |
| --- | --- |
| NACK 收到缺失片清单 | 只重传清单里未被确认的分片；并把该消息 `last_sent` 重置为现在（RTO 重新计时） |
| RTO 超时 | 每轮只处理 1 条消息、最多补 8 片，从上次停下的位置轮转补洞；`rto *= 2`，上限 1 s |

RTO 扫描的前提：**发送队列为空**。队列里还有没发出去的数据时，“超时”只是还没轮到它发，不能算丢包。

RTO 计算（RFC6298 变体）：

    RTO = clamp(2 × SRTT + max(20 ms, 4 × RTTVAR), 200 ms, 1000 ms)
    无样本时 = 200 ms

RTT 采样只接受“单分片 + 未重传 + 入队时队列为空”的消息 ACK，多片消息要等整条收齐才回 ACK，拿来当样本会把 RTO 估偏。采样公式：

    RTTVAR = 0.75 × RTTVAR + 0.25 × |SRTT - 样本|   （首个样本直接取差值）
    SRTT   = 0.875 × SRTT   + 0.125 × 样本

### 6.5 保活与死链

- 每 1 秒发一次 PING，**不论是否在传数据**（忙时也要有 RTT 样本，否则 RTO 会一直停在最小值）；
- 连续 6 秒没收到对端**任何**包 → `readMessage` 抛 `LinkDeadException`；
- 中继模式下 PING 同样走中继，因此空闲时也能维持房间存活（房间 TTL 60 秒）。

### 6.6 参数总表

| 参数 | 值 | 说明 |
| --- | --- | --- |
| MTU_PAYLOAD | 1200 | 单片负载 |
| FLUSH_BURST | 4 | 单轮 flush 最多发送的数据报数 |
| PUMP_BATCH | 256 | 单轮最多收包数 |
| OUT_QUEUE_MAX | 16384 | 发送队列上限，超出丢最旧（由重传补） |
| MAX_INFLIGHT_MSGS | 32 | 在途消息条数窗口 |
| MAX_INFLIGHT_BYTES | 256 KiB | 在途字节窗口 |
| MIN_RTO / MAX_RTO | 200 ms / 1 s | 重传计时边界 |
| DRIVE_BATCH | 1 | 单轮 RTO 处理的消息条数 |
| RTO_BURST | 8 | 单轮单条消息最多补的分片数 |
| PING_IDLE | 1 s | 保活间隔 |
| DEAD_AFTER | 6 s | 死链判定 |
| SOCKET_BUFFER | 4 MiB | socket 收发缓冲目标值（Android 上通过 `setReceiveBufferSize` 尽力设置） |

---

## 7. 信令与打洞

**字节序：信令层全部小端。** 与第 5 节相反，这是有意的（信令是控制面，与现有消息层风格一致）。

### 7.1 消息表

| 类型 | 名称 | 方向 | 字段（小端） |
| --- | --- | --- | --- |
| 0x01 | REGISTER | 对端 → 中继 | room u32, role u8（1 = 被控端，2 = 主控端） |
| 0x81 | REGISTER_OK | 中继 → 对端 | room u32, tag u32 |
| 0x02 | CONNECT | 本端 → 中继 | room u32 |
| 0x82 | CONNECT_OK | 中继 → 本端 | room u32, tag u32, host_addr AddrPort |
| 0x83 | PEER_WANTS | 中继 → 被控端 | room u32, client_addr AddrPort |
| 0x84 | ROOM_EMPTY | 中继 → 本端 | room u32 |
| 0x03 | KEEPALIVE | 对端 → 中继 | room u32, tag u32 |
| 0x10 | RELAY_OUT | 对端 → 中继 | dst_tag u32, payload |
| 0x90 | RELAY_IN | 中继 → 对端 | src_tag u32, payload |

### 7.2 AddrPort 编码

    版本 u8（4 或 6） | 端口 u16 小端 | 地址 16 字节

- IPv4：前 4 字节为地址，后 12 字节填 0；
- IPv6：完整 16 字节；
- 解码时版本既不是 4 也不是 6 → 协议错误。

### 7.3 房间与超时

| 参数 | 值 |
| --- | --- |
| 默认中继端口 | UDP 7801 |
| REGISTER 重试 | 3 次 × 3 秒 |
| CONNECT 重试 | 3 次 × 3 秒 |
| KEEPALIVE 间隔 | 1 秒（等对端期间） |
| 房间存活 TTL（中继侧） | 60 秒，超时后客户端收到 ROOM_EMPTY |
| 打洞探测间隔 | 50 ms |
| 打洞超时 | 2000 ms（`relay` 模式跳过，直接判定失败） |

### 7.4 打洞算法

双方**同时**向对方公网地址发送 1 字节 `0xFF` 探测包，收到来自该地址的**任意**包即判定直连成功：

    被控端：REGISTER(room, host) → REGISTER_OK(tag) → [等 PEER_WANTS，期间每秒 KEEPALIVE]
           → 收到 PEER_WANTS(client_addr) → punch(client_addr, 2s)
    主控端：CONNECT(room) → CONNECT_OK(tag, host_addr) → punch(host_addr, 2s)

判定结果只可能是两者之一：

- `Direct`：2 秒内收到来自对端地址的任意 UDP 包；
- `Failed`：超时 → 改走 relay。

由于双方同时发探测包，任一方能打到对方时对方也必然能看到自己的包，判定天然一致。唯一的不对称来自单边 NAT 行为异常，此时由“建立后 6 秒收不到 ACK/PONG → 判定死链 → 阶梯重试”兜底。

### 7.5 降级到 relay

打洞失败后**不关 socket、不换端口**——继续用同一个 socket，只把发送目标从“对端地址”改成“中继地址”，并给每个包加 `0x10` 信封、`dst_tag = 0`。

这样做的原因：打洞与 relay 共用同一个本地端口，NAT 映射无需重建，切换是零成本的。

### 7.6 建立时序

    1. 被控端 → 中继：REGISTER(room, role=host)，失败重试 3 次 × 3 秒
    2. 中继 → 被控端：REGISTER_OK(room, tag)
    3. 被控端 → 中继：每 1 秒 KEEPALIVE(room, tag)，维持房间存活（TTL 60 秒）
    4. 主控端 → 中继：CONNECT(room)，失败重试 3 次 × 3 秒
    5. 中继 → 主控端：CONNECT_OK(room, tag, host_addr)；房间无人则 ROOM_EMPTY
    6. 中继 → 被控端：PEER_WANTS(room, client_addr)
    7. 双方互发 0xFF 探测（间隔 50 ms，超时 2 秒）
    8a. 打通 → direct_udp：双方直接收发
    8b. 打不通 → relay_udp：全部包经中继转发，dst_tag = 0

---

## 8. 路径选择阶梯

### 8.1 尝试顺序与预算

| 步骤 | 条件 | 超时 | 失败后 |
| --- | --- | --- | --- |
| 1 | 已配置信令且策略 ≠ tcp/off | CONNECT 3×3 s + 打洞 2 s ≈ 11 s | 进入第 2 步 |
| 2 | 第 1 步打洞失败，或策略 = relay | 无额外等待，复用同一 socket | 中继不可达则进第 3 步 |
| 3 | 始终可用 | TCP connect 6 s + 握手 8 s | 报错回连接页 |

策略取值（与 UI/Intent 对应）：

| 策略 | 行为 |
| --- | --- |
| `auto`（默认） | direct → relay → tcp |
| `direct` | 只允许 direct，失败即报错（调试用） |
| `relay` | 跳过打洞，直接 relay |
| `tcp` | 跳过 P2P，直接 TCP（等价现状） |
| `off` | 同 `tcp` |

### 8.2 路径记忆

最近一次成功的路径写入 `SharedPreferences`（键 `lrc.path.last`），下次连接把它提到最前尝试，但**总要**保留 TCP 兜底。

目的：同一网络环境下重复连接时省掉约 11 秒的探测开销。网络环境变化（换网、信令不可达）时自动回落默认顺序。

### 8.3 建立后的自愈

- UDP 路径建立后若 6 秒收不到任何包 → 视为死链，断开并（可选）自动按阶梯重连一次；
- 中继不可达（CONNECT 超时）→ 直接降级 TCP，不重试打洞；
- 打洞成功但数据不通 → 由 6 秒判死触发整体重试，**不做**“UDP 内热切 relay”（本版简化）。

### 8.4 同 Wi-Fi / 同局域网

P2P 只交换“中继看到的地址”，也就是双方的 NAT 外网映射地址；**同网段不会天然直连**。实际结果取决于路由器是否支持 NAT 回环（hairpin）：

| 子场景 | 结果 | 说明 |
| --- | --- | --- |
| 同 Wi-Fi，路由器支持 hairpin | `direct_udp` | 信令走外网，数据在路由器内部回环，RTT 约 1–3 ms |
| 同 Wi-Fi，路由器不支持 hairpin 或为对称型 NAT | `relay_udp` | 明明在同一网段，数据却绕公网一圈，延迟与中继带宽都不划算 |
| 无外网 / 中继不可达 | `tcp` | 用局域网 IP 直连，局域网内最快 |
| 路由器开了 AP 隔离（客户端隔离） | 两条 LAN 路径都不通 | 只能走中继 |

对策（按改动量排序）：

1. **零改动**：地址栏填局域网 IP，路径策略选 `tcp`；
2. **建议纳入 v1**：连接前先用 300 ms 对用户填写的地址做一次 TCP 探测，命中则直接 `tcp`，跳过整个 P2P 阶梯——同网段场景下这是最快、最省中继带宽的路径；
3. **v2 再做**：信令携带本机网卡候选地址（或局域网 mDNS 发现），实现“同网段必直连”。

> 推论：P2P 阶梯的约 11 秒预算，在“同网段但无 hairpin”时是纯浪费——这正是对策 2 的价值所在。

---

## 9. Kotlin 接口设计

### 9.1 类型

    enum class Path(val wireName: String) {
        TCP("tcp"), DIRECT_UDP("direct_udp"), RELAY_UDP("relay_udp")
    }

    data class LinkStats(
        val rttMs: Float,
        val lossPermille: Int,
        val retransmits: Long,
        val inflight: Int,
        val pending: Int,
        val amplification: Double,
    )

    class LinkDeadException(message: String) : IOException(message)

### 9.2 UdpLink 构造函数

    class UdpLink(
        private val channel: DatagramChannel,        // 已绑定、非阻塞
        private val peer: InetSocketAddress,         // direct 时为对端地址；relay 时为中继地址
        private val mode: UdpMode,                   // Direct | Relay(relay, srcTag, dstTag)
        private val deadAfterMs: Long = 6000,
    ) : Link

驱动线程在构造后启动；`close()` 关闭 channel、停止线程、投递哨兵唤醒读者。

### 9.3 RelayClient

    object RelayClient {
        fun connect(relay: InetSocketAddress, room: Int, punchTimeoutMs: Int): Established
        fun register(relay: InetSocketAddress, room: Int): HostSession   // 仅供本机自测
    }

    class Established(
        val channel: DatagramChannel,
        val peer: InetSocketAddress,
        val mode: UdpMode,
        val directPeer: InetSocketAddress?,
    )

错误：`RelayException.RoomEmpty`（房间无人）、`RelayException.Timeout`（中继无响应）、`RelayException.Protocol`。

### 9.4 与会话层的对接

`LrcSession` 的改动保持在 40 行以内：

| 现状 | 改为 |
| --- | --- |
| 构造参数 `host: String, port: Int` | `link: Link`（或 `endpoint: Endpoint` 由内部建链） |
| `Socket()` + `DataInputStream` | `Link.readMessage(timeoutMs)` |
| `read()` 读 4 字节长度前缀 | 移到 `TcpLink` 内部 |
| `send()` 加帧头 | `Link.sendMessage()` |
| `soTimeout = 8000` 握手超时 | `readMessage(8000)` |

---

## 10. 集成改动清单

| 文件 | 改动 |
| --- | --- |
| `app/src/main/java/.../net/Link.kt` | **新增**：接口、`Path`、`LinkStats`、`LinkDeadException` |
| `app/src/main/java/.../net/TcpLink.kt` | **新增**：长度前缀收发 |
| `app/src/main/java/.../net/UdpLink.kt` | **新增**：第 5、6 节全部逻辑 |
| `app/src/main/java/.../net/RelayClient.kt` | **新增**：第 7 节全部逻辑 |
| `app/src/main/java/.../net/PathSelector.kt` | **新增**：阶梯 + 路径记忆 |
| [net/LrcSession.kt](app/src/main/java/com/example/lrcdesktop/p3c9f2a17/net/LrcSession.kt) | **修改**：改用 Link；状态回调带上 path |
| [content/HomePage.kt](app/src/main/java/com/example/lrcdesktop/p3c9f2a17/content/HomePage.kt) | **修改**：新增“信令地址/房间号”输入；连上后在状态栏显示 `path` |
| [AndroidManifest.xml](app/src/main/AndroidManifest.xml) | **修改**：按需加 `ACCESS_NETWORK_STATE`（判断是否 Wi-Fi） |
| [AGENTS.md](AGENTS.md) | **修改**：能力表与“未实现”清单同步 |

Intent extras 扩展（用于免点击联调）：

    --es lrc.signal 10.0.2.2:7801    # 信令地址（不给则只走 TCP）
    --ei lrc.room 1234               # 房间号
    --es lrc.path auto               # auto | direct | relay | tcp

---

## 11. 测试计划

### 11.1 纯逻辑单测（`app/src/test`，无 Android 依赖）

| 用例 | 断言 |
| --- | --- |
| 分片/重组 | 1 B、1200 B、1201 B、1 MiB 消息重组后逐字节相等 |
| seq 回绕 | `0xFFFFFFFF → 0` 时 `seqLt` 判断与交付顺序正确 |
| ACK 位图 | 乱序收到 1、2、4 后 `ack_bits` 能表达 4，且不误报 3 |
| NACK 生成 | 只报 `max_frag` 之前缺口；300 ms 后才报尾部 |
| RTO 计算 | 无样本=200 ms；SRTT=90 ms 时落在 200 与 1000 之间且 > 2×SRTT |
| 信令编解码 | 9 种消息往返一致；IPv4/IPv6 AddrPort 往返一致 |
| 信封 | relay 模式封包/剥壳对称；1 字节 0xFF 被丢弃 |

### 11.2 回环可靠性（JVM 或 instrumented）

- 两个 `UdpLink` 走 127.0.0.1，中间插入丢包/乱序代理（10% 丢包、20% 乱序）；
- 连续发送 1000 条消息（含一条 1 MiB），断言：全部按序交付、内容一致、无重复交付；
- 空闲 30 秒不发送，断言链路未被判死（PING 生效）；
- 完全静默一方 7 秒，断言另一方 `readMessage` 抛 `LinkDeadException`。

### 11.3 联调

| 场景 | 环境 | 期望 |
| --- | --- | --- |
| relay 路径 | 模拟器 + 本机中继 + 对端 | 日志 `path=relay_udp`，1080p 30fps 连续 10 分钟不断流 |
| direct 路径 | 真机 + 同局域网（路由器支持 hairpin） | 日志 `path=direct_udp`；杀掉中继进程后画面继续 |
| 无 hairpin 的同网段 | 真机 + 同局域网（关掉 NAT 回环） | 预期 `relay_udp`；验证 8.4 的本地 TCP 探测能提前命中 `tcp` |
| 中继不可达 | 填错误信令地址 | 自动回退 `path=tcp`，总耗时 < 15 秒 |
| 房间无人 | 对端未启动 | 收到 ROOM_EMPTY → 回退 TCP |
| 断网 | 断开 Wi-Fi | 6 秒内 UI 显示断开原因，回连接页 |

> 注意：模拟器的出站连接会被 NAT 成 127.0.0.1，可能与对端形成“伪直连”。以日志里的 `path=` 为准，不要假设模拟器一定走 relay。

### 11.4 验收标准

| 编号 | 标准 |
| --- | --- |
| A1 | 11.1 全部单测通过，且能随 `gradlew test` 一起跑 |
| A2 | 11.2 可靠性用例通过（含 10% 丢包场景） |
| A3 | 现有 TCP 路径零回归：`assembleDebug` 通过，连接、收流、输入行为与今天一致 |
| A4 | 三条路径都能在 UI 上明确显示，日志与 UI 一致 |
| A5 | 任一路径失败都能在 15 秒内降级，不出现无提示卡死 |
| A6 | 1 小时直连会话内存增长 < 30 MiB、无 ANR |

---

## 12. 里程碑

| 阶段 | 内容 | 退出条件 |
| --- | --- | --- |
| S1 | `Link` 抽象 + `TcpLink` 重构 | `assembleDebug` 通过，TCP 行为零变化（A3） |
| S2 | `UdpLink` 内核 + 单测 | 回环可靠性用例通过（A2）；死链判定正确 |
| S3 | `RelayClient` + relay 路径 | 模拟器走 `relay_udp` 稳定 10 分钟 |
| S4 | 打洞 + `PathSelector` 阶梯 | 真机 `direct_udp`；失败自动降级 |
| S5 | UI、路径记忆、统计与文档 | A4、A5、A6；AGENTS.md 同步 |

每阶段结束都要跑一次完整 `assembleDebug`，避免到 S5 才发现接线错误。

---

## 13. 风险与未决问题

### 13.1 风险

| 编号 | 风险 | 影响 | 缓解 |
| --- | --- | --- | --- |
| R1 | 单地址打洞对对称型 NAT 无效 | 只走中继，带宽成本上升 | relay 兜底；多候选地址列为本版非目标 |
| R2 | 4K 全帧可能超过 8 MiB 上限 | 大分辨率下整帧发送失败 | 现阶段限制在 1920×1080；窗口模式可规避；后续放宽 MAX_FRAGS |
| R3 | UDP 无传输加密，中继可见明文 | 隐私 | 现有 HMAC 只做鉴权不做加密；加密另行立项 |
| R4 | Android 息屏/Doze 会切断 UDP | 后台必然断流 | 前台保持；断线回连接页；不承诺后台常驻 |
| R5 | 切网（Wi-Fi ↔ 蜂窝）后地址失效 | 连接卡死 | 6 秒判死 + 重连；路径记忆在换网时失效需容错 |
| R6 | RTO/NACK 放大导致中继流量翻倍 | 费用 | 沿用 32 条/256 KiB 窗口与 4 包突发限速 |
| R7 | 中继只认房间号，无鉴权 | 任何人知道房间号可占用 | 应用层 HMAC 密码仍在；房间号视为弱凭据 |
| R8 | 同网段两端因 hairpin 失败绕公网中继 | 延迟升高、中继带宽浪费、阶梯空等约 11 秒 | 见 8.4 的本地 TCP 探测（对策 2） |
| R9 | 窗口模式 60 fps 下 UDP 在途窗口偏小 | 高码率时 backlog 排队、RTT 抖动 | 窗口模式实测后再定是否把 MAX_INFLIGHT_BYTES 提到 512 KiB |

### 13.2 未决问题

| 编号 | 问题 | 待定方式 |
| --- | --- | --- |
| Q1 | 房间号由用户手输还是由账号体系分配 | 本版手输 + 随机生成按钮 |
| Q2 | 中继地址是否内置默认值 | 本版手输，留 `BuildConfig` 默认值位 |
| Q3 | 断线是否自动重连 | 本版不自动，留 S5 评估 |
| Q4 | TCP 路径是否也加“对端静默判死” | 本版不动，避免改变现有行为 |
| Q5 | 同网段是否启用“本地 TCP 探测优先” | 倾向启用（见 8.4 对策 2），待确认 |

---

## 14. 附录：驱动线程伪代码

    loop {
        if (closed) break

        // 1. 发：最多 4 个数据报
        repeat(max = FLUSH_BURST) { channel.write(nextQueued()) ?: break }

        // 2. 收：最多 256 个包
        repeat(max = PUMP_BATCH) { channel.read(buf) ?: break; handlePacket(buf) }

        // 3. 定时器
        if (now - lastPing >= 1s)  sendPing()
        if (ackDue())               sendAck(force = false)
        if (outQueue.isEmpty())    scanRto()        // 每轮最多 1 条 × 8 片
        if (now - lastRecvAny > 6s) { dead = true; break }

        // 4. 阻塞等待：取所有定时器里最近的截止时间，最长 20 ms
        selector.select(min(nextDeadline - now, 20ms))
    }

`readMessage(timeoutMs)` 从阻塞队列取消息；`close()` 关闭 channel（唤醒 select）、置位 closed、投递哨兵。

---

## 15. 变更记录

| 版本 | 日期 | 说明 |
| --- | --- | --- |
| v1-draft | 2026-12-04 | 首版：路径阶梯、UDP 线格式、信令打洞、接口与测试计划 |
