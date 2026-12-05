package com.example.lrcdesktop.p3c9f2a17.net

import android.util.Log
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.nio.ByteBuffer
import java.nio.channels.DatagramChannel
import java.nio.channels.SelectionKey
import java.nio.channels.Selector
import java.util.ArrayDeque

/** 信令/打洞错误分类（P2P 规范 §9.3）。 */
enum class RelayErrorKind { ROOM_EMPTY, TIMEOUT, PROTOCOL, IO }

class RelayException(val kind: RelayErrorKind, message: String, cause: Throwable? = null) : IOException(message, cause)

/**
 * relay 信令消息（P2P 规范 §7.1）。
 *
 * **信令层全部小端**，与第 5 节可靠 UDP（大端）相反，实现时不要混用。
 */
sealed class RelayMsg {
    class Register(val room: Int, val role: Int) : RelayMsg()
    class RegisterOk(val room: Int, val tag: Int) : RelayMsg()
    class Connect(val room: Int) : RelayMsg()
    class ConnectOk(val room: Int, val tag: Int, val host: InetSocketAddress) : RelayMsg()
    class PeerWants(val room: Int, val client: InetSocketAddress) : RelayMsg()
    class RoomEmpty(val room: Int) : RelayMsg()
    class Keepalive(val room: Int, val tag: Int) : RelayMsg()

    /** relay 转发：dst_tag=0 表示"同房间的另一端"（由 relay 按房间路由）。 */
    class RelayOut(val dstTag: Int, val payload: ByteArray) : RelayMsg()

    /** relay 转发回来的内层包。 */
    class RelayIn(val srcTag: Int, val payload: ByteArray) : RelayMsg()

    fun encode(): ByteArray {
        val w = ByteWriter()
        when (this) {
            is Register -> {
                w.u8(T_REGISTER); w.u32(room); w.u8(role)
            }
            is RegisterOk -> {
                w.u8(T_REGISTER_OK); w.u32(room); w.u32(tag)
            }
            is Connect -> {
                w.u8(T_CONNECT); w.u32(room)
            }
            is ConnectOk -> {
                w.u8(T_CONNECT_OK); w.u32(room); w.u32(tag); putAddr(w, host)
            }
            is PeerWants -> {
                w.u8(T_PEER_WANTS); w.u32(room); putAddr(w, client)
            }
            is RoomEmpty -> {
                w.u8(T_ROOM_EMPTY); w.u32(room)
            }
            is Keepalive -> {
                w.u8(T_KEEPALIVE); w.u32(room); w.u32(tag)
            }
            is RelayOut -> {
                w.u8(T_RELAY_OUT); w.u32(dstTag); w.bytes(payload)
            }
            is RelayIn -> {
                w.u8(T_RELAY_IN); w.u32(srcTag); w.bytes(payload)
            }
        }
        return w.toByteArray()
    }

    override fun toString(): String = when (this) {
        is Register -> "REGISTER(room=$room, role=$role)"
        is RegisterOk -> "REGISTER_OK(room=$room, tag=$tag)"
        is Connect -> "CONNECT(room=$room)"
        is ConnectOk -> "CONNECT_OK(room=$room, tag=$tag, host=$host)"
        is PeerWants -> "PEER_WANTS(room=$room, client=$client)"
        is RoomEmpty -> "ROOM_EMPTY(room=$room)"
        is Keepalive -> "KEEPALIVE(room=$room, tag=$tag)"
        is RelayOut -> "RELAY_OUT(dst=$dstTag, " + payload.size + "B)"
        is RelayIn -> "RELAY_IN(src=" + srcTag + ", " + payload.size + "B)"
    }

    companion object {
        const val T_REGISTER = 0x01
        const val T_REGISTER_OK = 0x81
        const val T_CONNECT = 0x02
        const val T_CONNECT_OK = 0x82
        const val T_PEER_WANTS = 0x83
        const val T_ROOM_EMPTY = 0x84
        const val T_KEEPALIVE = 0x03

        /** relay 媒体转发（P2P 规范 §7.5）。 */
        const val T_RELAY_OUT = 0x10
        const val T_RELAY_IN = 0x90

        const val ROLE_HOST = 1
        const val ROLE_CLIENT = 2

        const val DEFAULT_RELAY_PORT = 7801
        const val REGISTER_TRIES = 3
        const val REGISTER_TIMEOUT_MS = 3000
        const val KEEPALIVE_INTERVAL_MS = 1000
        const val PUNCH_INTERVAL_MS = 50
        const val PUNCH_BYTE = 0xFF.toByte()

        /** AddrPort：u8 版本(4/6) + u16 端口（小端） + 16 字节地址。 */
        fun putAddr(w: ByteWriter, addr: InetSocketAddress) {
            val raw = addr.address?.address ?: ByteArray(4)
            if (raw.size == 4) {
                w.u8(4)
                w.u16(addr.port)
                w.bytes(raw)
                w.bytes(ByteArray(12))
            } else {
                w.u8(6)
                w.u16(addr.port)
                w.bytes(raw)
            }
        }

        /** 版本既不是 4 也不是 6 → 协议错误。 */
        fun readAddr(r: ByteReader): InetSocketAddress {
            val ver = r.u8()
            val port = r.u16()
            val raw = r.bytes(16)
            return when (ver) {
                4 -> InetSocketAddress(InetAddress.getByAddress(raw.copyOfRange(0, 4)), port)
                6 -> InetSocketAddress(InetAddress.getByAddress(raw), port)
                else -> throw ProtocolException("非法 AddrPort 版本: " + ver)
            }
        }

        fun decode(buf: ByteArray): RelayMsg {
            val r = ByteReader(buf)
            return when (val type = r.u8()) {
                T_REGISTER -> Register(r.u32(), r.u8())
                T_REGISTER_OK -> RegisterOk(r.u32(), r.u32())
                T_CONNECT -> Connect(r.u32())
                T_CONNECT_OK -> ConnectOk(r.u32(), r.u32(), readAddr(r))
                T_PEER_WANTS -> PeerWants(r.u32(), readAddr(r))
                T_ROOM_EMPTY -> RoomEmpty(r.u32())
                T_KEEPALIVE -> Keepalive(r.u32(), r.u32())
                T_RELAY_OUT -> RelayOut(r.u32(), r.bytes(r.remaining()))
                T_RELAY_IN -> RelayIn(r.u32(), r.bytes(r.remaining()))
                else -> throw ProtocolException("未知信令类型 0x" + Integer.toHexString(type))
            }
        }
    }
}

/** 打洞/信令完成后的产物：一个已绑定到对端地址的 UDP channel。 */
class Established(
    val channel: DatagramChannel,
    val peer: InetSocketAddress,
    /** true = 打洞失败，媒体改由 relay 转发（同一个 channel，relay 已记住这个源地址）。 */
    val viaRelay: Boolean = false,
)

/**
 * relay 信令 + 打洞客户端（P2P 规范 §7）。
 *
 * 主控端走 [connect]：CONNECT 拿房间对端地址 → 双向 0xFF 探测 → 成功返回直连；失败抛异常。
 * [register] 是被控端侧供本机自测/端到端测试使用。
 */
object RelayClient {
    /**
     * 建立 P2P 直连链路：CONNECT 拿对端地址 → 双向 0xFF 打洞。
     *
     * 打洞失败直接抛 [RelayException]；需要兜底请用 [connectOrRelay]。
     *
     * @param punchTimeoutMs 打洞预算（毫秒），必须 > 0
     */
    fun connect(
        relay: InetSocketAddress,
        room: Int,
        punchTimeoutMs: Int,
        tries: Int = RelayMsg.REGISTER_TRIES,
        perTryTimeoutMs: Int = RelayMsg.REGISTER_TIMEOUT_MS,
    ): Established = connectSession(relay, room, punchTimeoutMs, tries, perTryTimeoutMs, allowRelay = false)

    /**
     * 同 [connect]，但打洞失败时**不抛异常**，改为返回 relay 转发模式。
     *
     * 对称 NAT（手机热点 / 运营商 CGNAT）或同 NAT 且路由器不做 hairpin 时，
     * 打洞在物理上不可能成功；这时由 relay 转发媒体，任何 NAT 组合都能连上，
     * 代价是媒体多绕一跳公网。
     */
    fun connectOrRelay(
        relay: InetSocketAddress,
        room: Int,
        punchTimeoutMs: Int,
        tries: Int = RelayMsg.REGISTER_TRIES,
        perTryTimeoutMs: Int = RelayMsg.REGISTER_TIMEOUT_MS,
        roomEmptyWaitMs: Int = 0,
    ): Established = connectSession(relay, room, punchTimeoutMs, tries, perTryTimeoutMs, allowRelay = true, roomEmptyWaitMs = roomEmptyWaitMs)

    private fun connectSession(
        relay: InetSocketAddress,
        room: Int,
        punchTimeoutMs: Int,
        tries: Int,
        perTryTimeoutMs: Int,
        allowRelay: Boolean,
        roomEmptyWaitMs: Int = 0,
    ): Established {
        val sess = UdpSession.open()
        var emptyWaitLeft = roomEmptyWaitMs
        var tag = 0
        var host: InetSocketAddress? = null
        try {
            // 1) CONNECT 重试 3 × 3 秒
            var attempt = 0
            while (attempt < tries && host == null) {
                attempt += 1
                sess.send(relay, RelayMsg.Connect(room).encode())
                val until = System.currentTimeMillis() + perTryTimeoutMs
                while (System.currentTimeMillis() < until) {
                    val pkt = sess.next((until - System.currentTimeMillis()).coerceAtLeast(1)) ?: break
                    val msg = try {
                        RelayMsg.decode(pkt.first)
                    } catch (_: Exception) {
                        null
                    } ?: continue
                    when (msg) {
                        is RelayMsg.ConnectOk -> if (msg.room == room) {
                            tag = msg.tag
                            host = msg.host
                        }
                        is RelayMsg.RoomEmpty -> if (msg.room == room) {
                            if (emptyWaitLeft <= 0) {
                                throw RelayException(RelayErrorKind.ROOM_EMPTY, "relay 房间 " + room + " 无人注册")
                            }
                            // 被控端收到 pending session 后才会去 relay 登记（最多等一个心跳周期）
                            Thread.sleep(300)
                            emptyWaitLeft -= 300
                            attempt -= 1
                        }
                        else -> Unit
                    }
                    if (host != null) break
                }
            }
            val hostAddr = host
                ?: throw RelayException(RelayErrorKind.TIMEOUT, "CONNECT room=" + room + " 超时（relay " + relay + " 没响应）")
            Log.i("lrc", "relay CONNECT_OK room=" + room + " tag=" + tag + " host=" + hostAddr)

            // 2) 打洞：双方同时向对端公网地址发 0xFF，收到对端包即直连成功
            val punched = punchTimeoutMs > 0 && punchSession(sess, hostAddr, punchTimeoutMs)
            if (!punched) {
                if (!allowRelay) {
                    throw RelayException(RelayErrorKind.TIMEOUT, "打洞失败（对端 " + hostAddr + "）")
                }
                // NAT 不给机会时不要失败：切 relay 转发，媒体走 relay 的 RELAY_OUT/RELAY_IN
                Log.i("lrc", "打洞失败，降级 relay 转发 relay=" + relay + " peer=" + hostAddr)
                return Established(sess.detachChannel(), hostAddr, viaRelay = true)
            }
            return Established(sess.detachChannel(), hostAddr)
        } catch (e: Throwable) {
            sess.closeQuietly()
            throw e
        }
    }

    /** 被控端侧登记房间（本机自测 / 端到端测试用）。 */
    fun register(
        relay: InetSocketAddress,
        room: Int,
        tries: Int = RelayMsg.REGISTER_TRIES,
        perTryTimeoutMs: Int = RelayMsg.REGISTER_TIMEOUT_MS,
    ): HostSession {
        val sess = UdpSession.open()
        try {
            var tag: Int? = null
            var attempt = 0
            while (attempt < tries && tag == null) {
                attempt += 1
                sess.send(relay, RelayMsg.Register(room, RelayMsg.ROLE_HOST).encode())
                val until = System.currentTimeMillis() + perTryTimeoutMs
                while (System.currentTimeMillis() < until) {
                    val pkt = sess.next((until - System.currentTimeMillis()).coerceAtLeast(1)) ?: break
                    val msg = try {
                        RelayMsg.decode(pkt.first)
                    } catch (_: Exception) {
                        null
                    } ?: continue
                    if (msg is RelayMsg.RegisterOk && msg.room == room) {
                        tag = msg.tag
                        break
                    }
                }
            }
            val t = tag ?: throw RelayException(RelayErrorKind.TIMEOUT, "REGISTER room=" + room + " 超时（relay " + relay + " 没响应）")
            return HostSession(sess, relay, room, t)
        } catch (e: Throwable) {
            sess.closeQuietly()
            throw e
        }
    }

}

/** 被控端信令会话（REGISTER / KEEPALIVE / PEER_WANTS / 打洞）。 */
class HostSession internal constructor(
    private val sess: UdpSession,
    private val relay: InetSocketAddress,
    val room: Int,
    val tag: Int,
) {
    /**
     * 等主控端来连：期间每秒 KEEPALIVE 维持房间存活（TTL 60 秒）。
     * @return 对端地址；超时返回 null
     */
    fun waitPeer(timeoutMs: Int): InetSocketAddress? {
        val deadline = System.currentTimeMillis() + timeoutMs
        var nextKeepalive = 0L
        while (System.currentTimeMillis() < deadline) {
            val now = System.currentTimeMillis()
            if (now >= nextKeepalive) {
                sess.send(relay, RelayMsg.Keepalive(room, tag).encode())
                nextKeepalive = now + RelayMsg.KEEPALIVE_INTERVAL_MS
            }
            val pkt = sess.next(minOf(nextKeepalive, deadline) - now) ?: continue
            val msg = try {
                RelayMsg.decode(pkt.first)
            } catch (_: Exception) {
                null
            } ?: continue
            if (msg is RelayMsg.PeerWants && msg.room == room) return msg.client
        }
        return null
    }

    fun punch(peer: InetSocketAddress, timeoutMs: Int): Boolean = punchSession(sess, peer, timeoutMs)

    fun detachChannel(): DatagramChannel = sess.detachChannel()

    fun close() = sess.closeQuietly()
}

/** 双方同时向 peer 发 0xFF 探测包；收到来自该地址的任意包即直连成功（规范 §7.4）。 */
internal fun punchSession(sess: UdpSession, peer: InetSocketAddress, timeoutMs: Int): Boolean {
    val deadline = System.currentTimeMillis() + timeoutMs
    var nextSend = 0L
    while (true) {
        val now = System.currentTimeMillis()
        if (now >= deadline) return false
        if (now >= nextSend) {
            sess.send(peer, byteArrayOf(RelayMsg.PUNCH_BYTE))
            nextSend = now + RelayMsg.PUNCH_INTERVAL_MS
        }
        val pkt = sess.next((minOf(nextSend, deadline) - now).coerceAtLeast(1)) ?: continue
        if (pkt.second == peer) return true
    }
}

/** 非阻塞 UDP 会话：信令/打洞阶段收发小包，完成后把 channel 交给 [UdpLink]。 */
internal class UdpSession private constructor(val channel: DatagramChannel) {
    private val selector: Selector = Selector.open()
    private val pending = ArrayDeque<Pair<ByteArray, InetSocketAddress>>()
    private val buf: ByteBuffer = ByteBuffer.allocate(4096)

    init {
        channel.configureBlocking(false)
        channel.register(selector, SelectionKey.OP_READ)
    }

    fun send(to: InetSocketAddress, data: ByteArray) {
        try {
            // Android 的 DatagramChannel 无 write(buf, addr) 重载，用 send()
            channel.send(ByteBuffer.wrap(data), to)
        } catch (e: Exception) {
            throw RelayException(RelayErrorKind.IO, "信令发送失败: " + (e.message ?: ""), e)
        }
    }

    /** 取下一包（最多等 timeoutMs）。 */
    fun next(timeoutMs: Long): Pair<ByteArray, InetSocketAddress>? {
        pending.pollFirst()?.let { return it }
        val until = System.currentTimeMillis() + timeoutMs.coerceAtLeast(1)
        while (true) {
            val remain = until - System.currentTimeMillis()
            if (remain <= 0) return null
            try {
                selector.select(remain)
            } catch (_: Exception) {
                return null
            }
            selector.selectedKeys().clear()
            drain()
            pending.pollFirst()?.let { return it }
        }
    }

    private fun drain() {
        while (true) {
            buf.clear()
            val from = try {
                channel.receive(buf)
            } catch (_: Exception) {
                return
            } ?: return
            val n = buf.position()
            buf.flip()
            val raw = ByteArray(n)
            buf.get(raw)
            pending.addLast(raw to (from as InetSocketAddress))
        }
    }

    /** 交出头寸：注销 selector，channel 保持非阻塞。 */
    fun detachChannel(): DatagramChannel {
        try {
            channel.keyFor(selector)?.cancel()
        } catch (_: Exception) {
        }
        try {
            selector.close()
        } catch (_: Exception) {
        }
        return channel
    }

    fun closeQuietly() {
        try {
            channel.close()
        } catch (_: Exception) {
        }
        try {
            selector.close()
        } catch (_: Exception) {
        }
    }

    companion object {
        fun open(): UdpSession {
            val ch = try {
                DatagramChannel.open()
            } catch (e: Exception) {
                throw RelayException(RelayErrorKind.IO, "打开 UDP channel 失败: " + (e.message ?: ""), e)
            }
            try {
                ch.socket().reuseAddress = true
                ch.bind(InetSocketAddress(0))
                ch.socket().receiveBufferSize = UdpWire.SOCKET_BUFFER
                ch.socket().sendBufferSize = UdpWire.SOCKET_BUFFER
            } catch (e: Exception) {
                try {
                    ch.close()
                } catch (_: Exception) {
                }
                throw RelayException(RelayErrorKind.IO, "绑定 UDP 端口失败: " + (e.message ?: ""), e)
            }
            return UdpSession(ch)
        }
    }
}
