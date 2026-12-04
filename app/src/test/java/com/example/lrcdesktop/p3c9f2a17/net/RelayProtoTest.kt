package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.net.InetSocketAddress

/** 信令层编解码单测（P2P 传输层规范 §11.1：9 种消息 + IPv4/IPv6 AddrPort）。 */
class RelayProtoTest {

    private val host = InetSocketAddress("192.168.1.42", 65535)
    private val client = InetSocketAddress("10.0.2.2", 7801)

    private fun roundtrip(msg: RelayMsg): RelayMsg = RelayMsg.decode(msg.encode())

    @Test
    fun registerRoundtrip() {
        val m = roundtrip(RelayMsg.Register(7, RelayMsg.ROLE_HOST)) as RelayMsg.Register
        assertEquals(7, m.room)
        assertEquals(1, m.role)
        assertEquals(6, RelayMsg.Register(7, RelayMsg.ROLE_HOST).encode().size)
    }

    @Test
    fun registerOkRoundtrip() {
        val m = roundtrip(RelayMsg.RegisterOk(7, 42)) as RelayMsg.RegisterOk
        assertEquals(7, m.room)
        assertEquals(42, m.tag)
        assertEquals(9, RelayMsg.RegisterOk(7, 42).encode().size)
    }

    @Test
    fun connectRoundtrip() {
        val m = roundtrip(RelayMsg.Connect(99)) as RelayMsg.Connect
        assertEquals(99, m.room)
        assertEquals(5, RelayMsg.Connect(99).encode().size)
    }

    @Test
    fun connectOkRoundtrip() {
        val m = roundtrip(RelayMsg.ConnectOk(7, 43, host)) as RelayMsg.ConnectOk
        assertEquals(7, m.room)
        assertEquals(43, m.tag)
        assertEquals(host, m.host)
        assertEquals(9 + 19, RelayMsg.ConnectOk(7, 43, host).encode().size)
    }

    @Test
    fun peerWantsRoundtrip() {
        val m = roundtrip(RelayMsg.PeerWants(7, client)) as RelayMsg.PeerWants
        assertEquals(7, m.room)
        assertEquals(client, m.client)
    }

    @Test
    fun roomEmptyRoundtrip() {
        val m = roundtrip(RelayMsg.RoomEmpty(7)) as RelayMsg.RoomEmpty
        assertEquals(7, m.room)
    }

    @Test
    fun keepaliveRoundtrip() {
        val m = roundtrip(RelayMsg.Keepalive(7, 42)) as RelayMsg.Keepalive
        assertEquals(7, m.room)
        assertEquals(42, m.tag)
    }

    @Test
    fun relayOutInCarryBinaryPayload() {
        val payload = ByteArray(256) { it.toByte() }
        val out = roundtrip(RelayMsg.RelayOut(43, payload)) as RelayMsg.RelayOut
        assertEquals(43, out.dstTag)
        assertArrayEquals(payload, out.payload)
        val send = RelayMsg.RelayOut(43, payload).encode()
        assertEquals(1 + 4 + payload.size, send.size)
        assertEquals(RelayMsg.T_RELAY_OUT, send[0].toInt() and 0xff)

        val inMsg = roundtrip(RelayMsg.RelayIn(42, payload)) as RelayMsg.RelayIn
        assertEquals(42, inMsg.srcTag)
        assertArrayEquals(payload, inMsg.payload)
        assertEquals(RelayMsg.T_RELAY_IN, RelayMsg.RelayIn(42, payload).encode()[0].toInt() and 0xff)
    }

    @Test
    fun ipv6AddrPortRoundtrip() {
        val v6 = InetSocketAddress("2460:20:100::1", 7801)
        val m = roundtrip(RelayMsg.ConnectOk(1, 2, v6)) as RelayMsg.ConnectOk
        assertEquals(v6, m.host)
    }

    @Test
    fun addrEncodingIsVersionPortThen16Bytes() {
        val w = ByteWriter()
        RelayMsg.putAddr(w, host)
        val b = w.toByteArray()
        assertEquals(19, b.size)
        assertEquals(4, b[0].toInt() and 0xff)
        // 端口小端
        assertEquals(65535 and 0xff, b[1].toInt() and 0xff)
        assertEquals((65535 ushr 8) and 0xff, b[2].toInt() and 0xff)
        assertArrayEquals(byteArrayOf(-64, -88, 1, 42), b.copyOfRange(3, 7))
        assertTrue(b.copyOfRange(7, 19).all { it == 0.toByte() })
    }

    @Test
    fun invalidAddrVersionRejected() {
        val w = ByteWriter()
        w.u8(5)
        w.u16(1234)
        w.bytes(ByteArray(16))
        try {
            RelayMsg.decode(byteArrayOf(RelayMsg.T_CONNECT_OK.toByte()) + w.toByteArray())
            fail("版本 5 应当被拒绝")
        } catch (_: ProtocolException) {
        }
    }

    @Test
    fun unknownTypeRejected() {
        try {
            RelayMsg.decode(byteArrayOf(0x7F, 0, 0, 0, 0))
            fail("未知信令类型应当抛 ProtocolException")
        } catch (_: ProtocolException) {
        }
    }

    @Test
    fun enumConstantsMatchSpec() {
        assertEquals(0x01, RelayMsg.T_REGISTER)
        assertEquals(0x81, RelayMsg.T_REGISTER_OK)
        assertEquals(0x02, RelayMsg.T_CONNECT)
        assertEquals(0x82, RelayMsg.T_CONNECT_OK)
        assertEquals(0x83, RelayMsg.T_PEER_WANTS)
        assertEquals(0x84, RelayMsg.T_ROOM_EMPTY)
        assertEquals(0x03, RelayMsg.T_KEEPALIVE)
        assertEquals(0x10, RelayMsg.T_RELAY_OUT)
        assertEquals(0x90, RelayMsg.T_RELAY_IN)
        assertEquals(7801, RelayMsg.DEFAULT_RELAY_PORT)
    }
}
