package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetSocketAddress

/** 可靠 UDP 线格式单测（P2P 传输层规范 §11.1）。 */
class UdpWireTest {

    @Test
    fun seqWrapCompare() {
        assertTrue(UdpWire.seqLt(0, 1))
        assertFalse(UdpWire.seqLt(1, 0))
        assertFalse(UdpWire.seqLt(7, 7))
        // 0xFFFFFFFF → 0 回绕
        assertTrue(UdpWire.seqLt(-1, 0)) // -1 == 0xFFFFFFFF
        assertFalse(UdpWire.seqLt(0, -1))
    }

    @Test
    fun u32BigEndianRoundtrip() {
        val b = ByteArray(4)
        UdpWire.putU32(b, 0, 0x01020304)
        assertArrayEquals(byteArrayOf(1, 2, 3, 4), b)
        assertEquals(0x01020304, UdpWire.readU32(b, 0))
        UdpWire.putU32(b, 0, -1)
        assertArrayEquals(byteArrayOf(-1, -1, -1, -1), b)
        assertEquals(-1, UdpWire.readU32(b, 0))
    }

    @Test
    fun fragCountBoundaries() {
        assertEquals(1, UdpWire.fragCount(1))
        assertEquals(1, UdpWire.fragCount(1200))
        assertEquals(2, UdpWire.fragCount(1201))
        assertEquals(6991, UdpWire.fragCount(8 * 1024 * 1024))
        assertTrue(UdpWire.fragCount(UdpWire.MAX_MESSAGE) <= UdpWire.MAX_FRAGS)
    }

    @Test
    fun dataFragmentLayout() {
        val payload = ByteArray(1201) { (it % 251).toByte() }
        val frag = UdpWire.dataFragment(UdpMode.Direct, 0x11223344, 0x01020304, 3, 2, payload, 1200, 1)
        assertEquals(UdpWire.DATA_HDR + 1, frag.size)
        assertEquals(UdpWire.TYPE_DATA, frag[0].toInt() and 0xff)
        assertEquals(0x11223344, UdpWire.readU32(frag, 1))
        assertEquals(0x01020304, UdpWire.readU32(frag, 5))
        assertEquals(3, UdpWire.readU16(frag, 9))
        assertEquals(2, UdpWire.readU16(frag, 11))
        assertEquals(1, UdpWire.readU16(frag, 13))
        assertEquals(payload[1200], frag[15])
    }

    @Test
    fun wrapDirectIsIdentity() {
        val inner = byteArrayOf(1, 2, 3)
        assertArrayEquals(inner, UdpWire.wrap(UdpMode.Direct, inner))
    }

    @Test
    fun wrapRelayAddsEnvelope() {
        val inner = ByteArray(UdpWire.CTRL_LEN) { it.toByte() }
        val relay = UdpMode.Relay(InetSocketAddress("127.0.0.1", 7801), 7, 0)
        val out = UdpWire.wrap(relay, inner)
        assertEquals(inner.size + UdpWire.RELAY_HDR, out.size)
        assertEquals(UdpWire.TYPE_RELAY_OUT, out[0].toInt() and 0xff)
        assertEquals(0, UdpWire.readU32(out, 1)) // dst_tag
        assertArrayEquals(inner, out.copyOfRange(5, out.size))
        // 入站信封是 0x90（RELAY_IN），剥壳后拿到内层包
        val inbound = ByteArray(5 + inner.size)
        inbound[0] = 0x90.toByte()
        UdpWire.putU32(inbound, 1, 42)
        System.arraycopy(inner, 0, inbound, 5, inner.size)
        val back = UdpWire.unwrapRaw(inbound, inbound.size)!!
        assertArrayEquals(inner, back)
    }

    @Test
    fun unwrapDropsPunchPacket() {
        assertNull(UdpWire.unwrapRaw(byteArrayOf(UdpWire.PUNCH_BYTE), 1))
        assertNull(UdpWire.unwrapRaw(ByteArray(8) { 1 }, 8))
        assertNull(UdpWire.unwrapRaw(byteArrayOf(UdpWire.TYPE_RELAY_IN.toByte()) + ByteArray(8) { 1 }, 9))
    }

    @Test
    fun unwrapDirectReturnsInput() {
        val raw = ByteArray(UdpWire.CTRL_LEN) { 7 }
        val out = UdpWire.unwrapRaw(raw, raw.size)
        assertNotNull(out)
        assertArrayEquals(raw, out)
    }

    @Test
    fun ackPacketEmptyNackIs20Bytes() {
        val p = UdpWire.ackPacket(9, 100, 0x80000000.toInt(), 12, 100, emptyList())
        assertEquals(20, p.size)
        assertEquals(UdpWire.TYPE_ACK, p[0].toInt() and 0xff)
        assertEquals(9, UdpWire.readU32(p, 1))
        assertEquals(100, UdpWire.readU32(p, 5))
        assertEquals(0x80000000.toInt(), UdpWire.readU32(p, 9))
        assertEquals(12, UdpWire.readU16(p, 13))
        assertEquals(100, UdpWire.readU32(p, 15))
        assertEquals(0, p[19].toInt() and 0xff)
    }

    @Test
    fun ackPacketWithMissingFrags() {
        val missing = listOf(2, 5, 1199)
        val p = UdpWire.ackPacket(1, 42, 1, 3, 42, missing)
        assertEquals(20 + missing.size * 2, p.size)
        assertEquals(3, p[19].toInt() and 0xff)
        val parsed = (0 until 3).map { UdpWire.readU16(p, 20 + it * 2) }
        assertEquals(missing, parsed)
    }

    @Test
    fun ackBitsLayout() {
        // bit(31-i) = 1 表示 ack+1+i 已收全
        val bits = (1 shl 31) or (1 shl 29)
        val p = UdpWire.ackPacket(0, 0, bits, 0, 0, emptyList())
        assertEquals(bits, UdpWire.readU32(p, 9))
        assertTrue(bits and (1 shl 31) != 0)
        assertTrue(bits and (1 shl 29) != 0)
        assertFalse(bits and (1 shl 30) != 0)
    }

    @Test
    fun controlPacketLayout() {
        val ping = UdpWire.controlPacket(UdpWire.TYPE_PING, 0x0A0B0C0D, 55)
        assertEquals(9, ping.size)
        assertEquals(UdpWire.TYPE_PING, ping[0].toInt() and 0xff)
        assertEquals(0x0A0B0C0D, UdpWire.readU32(ping, 1))
        assertEquals(55, UdpWire.readU32(ping, 5))
        val pong = UdpWire.controlPacket(UdpWire.TYPE_PONG, 1, 2)
        assertEquals(UdpWire.TYPE_PONG, pong[0].toInt() and 0xff)
    }
}
