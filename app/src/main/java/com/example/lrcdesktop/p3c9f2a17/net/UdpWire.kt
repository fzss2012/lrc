package com.example.lrcdesktop.p3c9f2a17.net

import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.net.InetSocketAddress

/**
 * 可靠 UDP 线格式（P2P 传输层规范 §5）。
 *
 * **本层全部使用大端（网络序）**，与握手/消息层（小端）不同，不要混用。
 * 这里只放纯函数，便于单测；状态机在 [UdpLink]。
 */
object UdpWire {
    /** 单片负载上限；加 15 字节头 ≤ 1225，避免 IP 分片。 */
    const val MTU_PAYLOAD = 1200
    const val MAX_FRAGS = 8192
    const val MAX_MESSAGE = 8 * 1024 * 1024
    const val DATA_HDR = 15
    const val ACK_HDR = 20
    const val CTRL_LEN = 9
    const val RELAY_HDR = 5
    const val MAX_NACK = 64

    const val TYPE_DATA = 0x01
    const val TYPE_ACK = 0x02
    const val TYPE_PING = 0x03
    const val TYPE_PONG = 0x04
    const val TYPE_RELAY_OUT = 0x10
    const val TYPE_RELAY_IN = 0x90

    /** 打洞探测包 */
    const val PUNCH_BYTE = 0xFF.toByte()

    // 发送侧窗口/限速（规范 §6.6）
    const val FLUSH_BURST = 4
    const val PUMP_BATCH = 256
    const val OUT_QUEUE_MAX = 16384
    const val MAX_INFLIGHT_MSGS = 32
    const val MAX_INFLIGHT_BYTES = 256 * 1024
    const val MIN_RTO_MS = 200
    const val MAX_RTO_MS = 1000
    const val DRIVE_BATCH = 1
    const val RTO_BURST = 8
    const val PING_IDLE_MS = 1000
    const val DEAD_AFTER_MS = 6000
    const val SOCKET_BUFFER = 4 * 1024 * 1024

    // ACK/NACK 限流（规范 §6.3）
    const val ACK_INTERVAL_MIN_MS = 5
    const val NACK_INTERVAL_MIN_MS = 20
    const val EXTRA_NACK = 3
    const val NACK_STALE_MS = 300

    /** 回绕安全比较：a < b。 */
    fun seqLt(a: Int, b: Int): Boolean = a - b < 0

    fun readU16(b: ByteArray, off: Int): Int =
        ((b[off].toInt() and 0xff) shl 8) or (b[off + 1].toInt() and 0xff)

    fun readU32(b: ByteArray, off: Int): Int =
        ((b[off].toInt() and 0xff) shl 24) or ((b[off + 1].toInt() and 0xff) shl 16) or
            ((b[off + 2].toInt() and 0xff) shl 8) or (b[off + 3].toInt() and 0xff)

    /** 一条消息需要的分片数。 */
    fun fragCount(size: Int): Int = (size + MTU_PAYLOAD - 1) / MTU_PAYLOAD

    /**
     * 把一个数据分片组包（含 relay 信封）。
     * 返回的字节数组即一个完整 UDP 数据报。
     */
    fun dataFragment(
        mode: UdpMode,
        connId: Int,
        seq: Int,
        frag: Int,
        fcnt: Int,
        payload: ByteArray,
        offset: Int,
        len: Int,
    ): ByteArray {
        val inner = ByteBuffer.allocate(DATA_HDR + len).order(ByteOrder.BIG_ENDIAN)
        inner.put(TYPE_DATA.toByte())
        inner.putInt(connId)
        inner.putInt(seq)
        inner.putShort(frag.toShort())
        inner.putShort(fcnt.toShort())
        inner.putShort(len.toShort())
        inner.put(payload, offset, len)
        return wrap(mode, inner.array())
    }

    /** 给内层包加 relay 信封（Direct 原样返回）。 */
    fun wrap(mode: UdpMode, inner: ByteArray): ByteArray {
        return when (mode) {
            UdpMode.Direct -> inner
            is UdpMode.Relay -> {
                val out = ByteArray(RELAY_HDR + inner.size)
                out[0] = TYPE_RELAY_OUT.toByte()
                putU32(out, 1, mode.dstTag)
                System.arraycopy(inner, 0, out, RELAY_HDR, inner.size)
                out
            }
        }
    }

    /**
     * 剥 relay 入站信封。返回内层包；长度不足（例如 1 字节 0xFF 打洞包）返回 null。
     */
    fun unwrapRaw(raw: ByteArray, len: Int): ByteArray? {
        val innerOff: Int
        val innerLen: Int
        if (len >= RELAY_HDR && raw[0] == TYPE_RELAY_IN.toByte()) {
            innerOff = RELAY_HDR
            innerLen = len - RELAY_HDR
        } else {
            innerOff = 0
            innerLen = len
        }
        if (innerLen < CTRL_LEN) return null
        if (innerOff == 0 && innerLen == raw.size) return raw
        return raw.copyOfRange(innerOff, innerOff + innerLen)
    }

    /** ACK/NACK 包（内层，未加 relay 信封）。 */
    fun ackPacket(
        connId: Int,
        ack: Int,
        bits: Int,
        recvWnd: Int,
        nackSeq: Int,
        missing: List<Int>,
    ): ByteArray {
        val cnt = minOf(missing.size, MAX_NACK)
        val b = ByteBuffer.allocate(ACK_HDR + cnt * 2).order(ByteOrder.BIG_ENDIAN)
        b.put(TYPE_ACK.toByte())
        b.putInt(connId)
        b.putInt(ack)
        b.putInt(bits)
        b.putShort(recvWnd.toShort())
        b.putInt(nackSeq)
        b.put(cnt.toByte())
        for (i in 0 until cnt) b.putShort(missing[i].toShort())
        return b.array()
    }

    /** PING/PONG 包（内层）。 */
    fun controlPacket(kind: Int, connId: Int, nonce: Int): ByteArray {
        val b = ByteBuffer.allocate(CTRL_LEN).order(ByteOrder.BIG_ENDIAN)
        b.put(kind.toByte())
        b.putInt(connId)
        b.putInt(nonce)
        return b.array()
    }

    fun putU32(b: ByteArray, off: Int, v: Int) {
        b[off] = ((v ushr 24) and 0xff).toByte()
        b[off + 1] = ((v ushr 16) and 0xff).toByte()
        b[off + 2] = ((v ushr 8) and 0xff).toByte()
        b[off + 3] = (v and 0xff).toByte()
    }

    /** 中继按房间路由的保留 dst tag。 */
    const val RELAY_DST_TAG_ROOM = 0

    // 信令层（小端）集中在 RelayClient.kt，与这里的大端线格式分开。
    fun addrOf(host: String, port: Int): InetSocketAddress = InetSocketAddress(host, port)
}
