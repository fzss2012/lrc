package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** relay 信封编解码 + relay 转发模式的端到端链路。 */
class RelayEnvelopeTest {

    private val relays = ArrayList<FakeRelayServer>()
    private val links = ArrayList<Link>()
    private val hosts = ArrayList<HostSession>()

    @After
    fun tearDown() {
        for (l in links) try { l.close() } catch (_: Exception) {}
        for (h in hosts) try { h.close() } catch (_: Exception) {}
        for (r in relays) try { r.close() } catch (_: Exception) {}
    }

    // ---- 信封纯函数 ----

    @Test
    fun wrapWritesTypeAndLittleEndianTag() {
        val inner = byteArrayOf(1, 2, 3, 4)
        val out = RelayEnvelope.wrap(inner)
        assertEquals(RelayEnvelope.HEADER + inner.size, out.size)
        assertEquals(0x10, out[0].toInt() and 0xff)
        // dst_tag = 0：四个字节全零（小端/大端在这里等价）
        assertEquals(0, out[1].toInt())
        assertEquals(0, out[2].toInt())
        assertEquals(0, out[3].toInt())
        assertEquals(0, out[4].toInt())
        assertArrayEquals(inner, out.copyOfRange(5, out.size))
    }

    @Test
    fun wrapEncodesNonZeroTagLittleEndian() {
        val out = RelayEnvelope.wrap(byteArrayOf(9), dstTag = 0x01020304)
        assertEquals(0x04, out[1].toInt() and 0xff)
        assertEquals(0x03, out[2].toInt() and 0xff)
        assertEquals(0x02, out[3].toInt() and 0xff)
        assertEquals(0x01, out[4].toInt() and 0xff)
        assertEquals(0x01020304, RelayEnvelope.srcTag(out))
    }

    @Test
    fun unwrapStripsRelayInOnly() {
        val inner = byteArrayOf(7, 8)
        val wrapped = byteArrayOf(0x90.toByte(), 1, 0, 0, 0, 7, 8)
        assertArrayEquals(inner, RelayEnvelope.unwrap(wrapped))
        // 直连包（首字节是可靠层类型）应当原样返回 null，交给上层按直连处理
        assertNull(RelayEnvelope.unwrap(byteArrayOf(0x01, 2, 3)))
        // 长度不足
        assertNull(RelayEnvelope.unwrap(byteArrayOf(0x90.toByte(), 1)))
        // 空
        assertNull(RelayEnvelope.unwrap(ByteArray(0)))
    }

    @Test
    fun relayOutAndInRoundTripThroughCodec() {
        val out = RelayMsg.RelayOut(0, byteArrayOf(5, 6, 7))
        val encoded = out.encode()
        assertEquals(RelayMsg.T_RELAY_OUT, encoded[0].toInt() and 0xff)
        val decoded = RelayMsg.decode(encoded) as RelayMsg.RelayOut
        assertEquals(0, decoded.dstTag)
        assertArrayEquals(byteArrayOf(5, 6, 7), decoded.payload)

        val inMsg = RelayMsg.RelayIn(0x1234, byteArrayOf(9))
        val decodedIn = RelayMsg.decode(inMsg.encode()) as RelayMsg.RelayIn
        assertEquals(0x1234, decodedIn.srcTag)
        assertArrayEquals(byteArrayOf(9), decodedIn.payload)
    }

    // ---- relay 转发模式端到端 ----

    @Test
    fun relayModeCarriesMessagesBothWays() {
        val relay = FakeRelayServer().start()
        relays.add(relay)
        val room = 77
        val host = RelayClient.register(relay.address, room)
        hosts.add(host)

        // punchTimeoutMs = 0 → 跳过打洞，直接进入 relay 转发模式
        val est = RelayClient.connectOrRelay(relay.address, room, punchTimeoutMs = 0)
        assertTrue("打洞被跳过时必须标记为 relay 转发", est.viaRelay)

        val hostLink = UdpLink(host.detachChannel(), relay.address, relay = relay.address)
        val clientLink = UdpLink(est.channel, est.peer, relay = relay.address)
        links.add(hostLink)
        links.add(clientLink)

        assertEquals(Path.RELAY_UDP, hostLink.path)
        assertEquals(Path.RELAY_UDP, clientLink.path)
        assertNotNull(clientLink.stats())

        val up = ByteArray(1300).also { it[0] = 42; it[1299] = 99 }
        clientLink.sendMessage(up)
        val gotUp = hostLink.readMessage(15000) ?: throw AssertionError("主控端 → 被控端 超时")
        assertEquals(1300, gotUp.size)
        assertEquals(42, gotUp[0].toInt() and 0xff)
        assertEquals(99, gotUp[1299].toInt() and 0xff)

        val down = ByteArray(300).also { it[0] = 7 }
        hostLink.sendMessage(down)
        val gotDown = clientLink.readMessage(15000) ?: throw AssertionError("被控端 → 主控端 超时")
        assertEquals(300, gotDown.size)
        assertEquals(7, gotDown[0].toInt() and 0xff)

        assertTrue("应当真的经过 relay 转发（relayed=" + relay.relayed.get() + "）", relay.relayed.get() > 0)
    }

    @Test
    fun directPathStillWinsWhenPunchSucceeds() {
        val relay = FakeRelayServer().start()
        relays.add(relay)
        val room = 88
        val host = RelayClient.register(relay.address, room)
        hosts.add(host)

        val punched = java.util.concurrent.atomic.AtomicBoolean(false)
        val t = Thread {
            val peer = host.waitPeer(5000) ?: return@Thread
            punched.set(host.punch(peer, 2000))
        }.apply { isDaemon = true }
        t.start()

        val link = PathSelector(Endpoint(relayHost(relay), room)).connect()
        links.add(link)
        t.join(5000)

        assertTrue("host 侧应打洞成功", punched.get())
        assertEquals("打洞成功时不应降级", Path.DIRECT_UDP, link.path)
    }

    private fun relayHost(r: FakeRelayServer): String {
        val host = r.address.address.hostAddress ?: "127.0.0.1"
        return host + ":" + r.address.port
    }
}
