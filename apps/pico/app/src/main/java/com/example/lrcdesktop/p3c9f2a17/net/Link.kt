package com.example.lrcdesktop.p3c9f2a17.net

import java.io.Closeable
import java.io.IOException
import java.net.InetSocketAddress

/**
 * 传输路径。
 *
 * - DIRECT_UDP：UDP 打洞成功，媒体点对点直传
 * - RELAY_UDP：打洞失败后的兜底，媒体经 relay 转发（任何 NAT 组合都能连，代价是多绕一跳）
 *
 * 没有 TCP 直连。
 */
enum class Path(val wireName: String) {
    DIRECT_UDP("direct_udp"),
    RELAY_UDP("relay_udp");
}

/** P2P 规范 §9.1 的链路统计。 */
data class LinkStats(
    val rttMs: Float,
    val lossPermille: Int,
    val retransmits: Long,
    val inflight: Int,
    val pending: Int,
    val amplification: Double,
)

/** UDP 连续 6 秒收不到对端任何包，或读错误。会话层据此断开并回连接页。 */
class LinkDeadException(message: String) : IOException(message)

/** 路径建立失败（信令不可达、房间无人、打洞失败等）。 */
class LinkException(message: String, cause: Throwable? = null) : IOException(message, cause)

/**
 * 会话层唯一依赖的传输抽象（P2P 规范 §4.3）。
 *
 * UDP 侧「一个数据报 = 一条消息」，消息体**不带**长度前缀。会话层永远只见「消息」。
 */
interface Link : Closeable {
    /** 当前路径，进日志与状态栏。 */
    val path: Path

    /** 入队即返回（不保证已出网）。线程安全。 */
    fun sendMessage(payload: ByteArray)

    /**
     * 阻塞最多 [timeoutMs] 毫秒读取一条完整消息。
     *
     * @return 一条消息；超时返回 null（**正常现象**，不能当断链）；
     * 死链抛 [LinkDeadException]；[close] 之后返回 null。
     */
    fun readMessage(timeoutMs: Int): ByteArray?

    /** 链路质量。 */
    fun stats(): LinkStats?
}

/**
 * 一次 P2P 连接的目标（P2P 规范 §8/§10）。
 *
 * @property signal 信令地址 "ip:port"（用于房间登记、地址交换和打洞）
 * @property room 房间号
 */
data class Endpoint(
    val signal: String,
    val room: Int = 1,
) {
    /** 信令地址解析；格式非法或未配置返回 null。 */
    fun signalAddress(): InetSocketAddress? {
        val raw = signal.trim().takeIf { it.isNotEmpty() } ?: return null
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

    override fun toString(): String = "signal=$signal room=$room"
}
