package com.example.lrcdesktop.p3c9f2a17.net

/**
 * relay 媒体信封（P2P 规范 §7.5），逐字节对齐 D:\lrc\crates\lrc-relay\src\lib.rs。
 *
 * 出站（peer→relay）：[0x10][dst_tag u32][内层包]
 * 入站（relay→peer）：[0x90][src_tag u32][内层包]
 *
 * **dst_tag 统一写 0**，表示"同房间的另一端"，由 relay 按房间路由——协议表里
 * PEER_WANTS / CONNECT_OK 都不携带对方的 tag，客户端拿不到对端的 tag。
 *
 * 字节序说明：relay 服务端用 u32::from_le_bytes 读 dst_tag，而 lrc-udp 写的是
 * to_be_bytes；因为取值恒为 0（四个字节全零），两种写法在线上一模一样。这里按
 * 服务端读取方式写小端。
 */
object RelayEnvelope {
    const val RELAY_OUT = 0x10
    const val RELAY_IN = 0x90

    /** dst_tag == 0：由 relay 按房间转发给另一端。 */
    const val DST_TAG_ROOM = 0

    /** 信封头长度：1 字节类型 + 4 字节 tag。 */
    const val HEADER = 5

    fun wrap(inner: ByteArray, dstTag: Int = DST_TAG_ROOM): ByteArray {
        val out = ByteArray(HEADER + inner.size)
        out[0] = RELAY_OUT.toByte()
        out[1] = (dstTag and 0xff).toByte()
        out[2] = ((dstTag ushr 8) and 0xff).toByte()
        out[3] = ((dstTag ushr 16) and 0xff).toByte()
        out[4] = ((dstTag ushr 24) and 0xff).toByte()
        System.arraycopy(inner, 0, out, HEADER, inner.size)
        return out
    }

    /**
     * 剥掉入站信封。
     *
     * @return 内层包；不是 RELAY_IN 信封（或长度不足）时返回 null，调用方按直连包处理。
     */
    fun unwrap(packet: ByteArray): ByteArray? {
        if (packet.size < HEADER) return null
        if ((packet[0].toInt() and 0xff) != RELAY_IN) return null
        return packet.copyOfRange(HEADER, packet.size)
    }

    /** 入站信封里的 src_tag（诊断用）。 */
    fun srcTag(packet: ByteArray): Int {
        if (packet.size < HEADER) return -1
        return (packet[1].toInt() and 0xff) or
            ((packet[2].toInt() and 0xff) shl 8) or
            ((packet[3].toInt() and 0xff) shl 16) or
            ((packet[4].toInt() and 0xff) shl 24)
    }
}
