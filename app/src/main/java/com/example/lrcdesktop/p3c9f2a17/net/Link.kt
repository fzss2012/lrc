package com.example.lrcdesktop.p3c9f2a17.net

import java.io.Closeable
import java.io.IOException
import java.net.InetSocketAddress

/**
 * 传输路径。名字直接进日志与 UI（P2P 传输层规范 §2）。
 *
 * 优先级：DIRECT_UDP > RELAY_UDP > TCP。
 */
enum class Path(val wireName: String) {
    TCP("tcp"),
    DIRECT_UDP("direct_udp"),
    RELAY_UDP("relay_udp");

    companion object {
        fun fromWire(name: String?): Path? = entries.firstOrNull { it.wireName == name }

        /** UDP 模式对应的路径名。 */
        fun of(mode: UdpMode): Path = when (mode) {
            UdpMode.Direct -> DIRECT_UDP
            is UdpMode.Relay -> RELAY_UDP
        }
    }
}

/** 路径选择策略（与 UI / Intent extras 对应，见 P2P 规范 §8.1）。 */
enum class PathPolicy(val wireName: String) {
    /** direct_udp → relay_udp → tcp（默认） */
    AUTO("auto"),

    /** 只允许 direct_udp，打洞失败即报错（调试用） */
    DIRECT("direct"),

    /** 跳过打洞，直接 relay_udp，失败回退 tcp */
    RELAY("relay"),

    /** 跳过 P2P，直接 TCP（等价现状） */
    TCP("tcp"),

    /** 同 tcp */
    OFF("off");

    /** 是否启用 P2P 阶梯（TCP/OFF 直接跳过）。 */
    fun udpEnabled(): Boolean = this == AUTO || this == DIRECT || this == RELAY

    companion object {
        fun fromWire(name: String?): PathPolicy =
            entries.firstOrNull { it.wireName.equals(name?.trim(), ignoreCase = true) } ?: AUTO
    }
}

/** P2P 规范 §9.1 的链路统计（TCP 路径为 null）。 */
data class LinkStats(
    val rttMs: Float,
    val lossPermille: Int,
    val retransmits: Long,
    val inflight: Int,
    val pending: Int,
    val amplification: Double,
)

/** UDP 连续 6 秒收不到对端任何包，或 TCP EOF / 读错误。会话层据此断开并回连接页。 */
class LinkDeadException(message: String) : IOException(message)

/** 路径建立失败（信令不可达、打洞失败、TCP connect 失败等）。 */
class LinkException(message: String, cause: Throwable? = null) : IOException(message, cause)

/** 可靠 UDP 的下行模式（P2P 规范 §5.6 / §9.2）。 */
sealed class UdpMode {
    /** 打洞成功，UDP 直发对端。 */
    object Direct : UdpMode()

    /**
     * 走 relay 转发：每个出站包加 5 字节信封，发往 [relay]。
     * 两个方向都填 dstTag = 0（中继按房间路由，双方拿不到对方 tag）。
     */
    class Relay(val relay: InetSocketAddress, val srcTag: Int, val dstTag: Int) : UdpMode() {
        override fun toString(): String = "Relay(relay=$relay, src=$srcTag, dst=$dstTag)"
    }
}

/**
 * 会话层唯一依赖的传输抽象（P2P 规范 §4.3）。
 *
 * 消息边界由实现负责：TCP 侧收发 4 字节小端长度前缀；UDP 侧「一个数据报 = 一条消息」，
 * 消息体**不带**长度前缀。会话层永远只见「消息」。
 */
interface Link : Closeable {
    /** 当前路径，进日志与状态栏。 */
    val path: Path

    /** 入队即返回（UDP 不保证已出网；TCP 已写出）。线程安全。 */
    fun sendMessage(payload: ByteArray)

    /**
     * 阻塞最多 [timeoutMs] 毫秒读取一条完整消息。
     *
     * @return 一条消息；超时返回 null（**正常现象**，不能当断链）；
     * 死链抛 [LinkDeadException]；[close] 之后返回 null。
     */
    fun readMessage(timeoutMs: Int): ByteArray?

    /** UDP 路径返回链路质量；TCP 返回 null。 */
    fun stats(): LinkStats?
}

/** 最近一次成功路径的记忆（规范 §8.2，Android 实现是 SharedPreferences）。 */
interface PathMemory {
    fun last(): Path?
    fun save(path: Path)
}

/** 单元测试 / 无 Context 场景的记忆实现。 */
class InMemoryPathMemory(initial: Path? = null) : PathMemory {
    @Volatile
    private var lastPath: Path? = initial

    override fun last(): Path? = lastPath
    override fun save(path: Path) {
        lastPath = path
    }
}

/**
 * 一次连接的目标（P2P 规范 §8/§10）。
 *
 * @property host TCP 兜底地址（被控端 --listen）
 * @property port TCP 兜底端口
 * @property signal 信令地址 "ip:port"；null = 不启用 P2P，只走 TCP
 * @property room 房间号
 * @property policy 路径策略
 * @property preferLocalTcpProbe 同网段优化：连接前 300 ms TCP 探测命中则直接走 TCP（规范 §8.4 对策 2）
 */
data class Endpoint(
    val host: String,
    val port: Int,
    val signal: String? = null,
    val room: Int = 1,
    val policy: PathPolicy = PathPolicy.AUTO,
    val preferLocalTcpProbe: Boolean = true,
    val connectTimeoutMs: Int = 6000,
) {
    /** 信令地址解析；格式非法或未配置返回 null（调用方回退 TCP）。 */
    fun signalAddress(): InetSocketAddress? {
        val raw = signal?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        val idx = raw.lastIndexOf(':')
        if (idx <= 0) return null
        val hostPart = raw.substring(0, idx)
        val port = raw.substring(idx + 1).toIntOrNull() ?: return null
        if (port !in 1..65535) return null
        return try {
            InetSocketAddress(hostPart, port).takeIf { !it.isUnresolved }
        } catch (_: Exception) {
            null
        }
    }

    override fun toString(): String =
        "$host:$port" + (signal?.let { " signal=$it room=$room policy=${policy.wireName}" } ?: " p2p=off")
}
