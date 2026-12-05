package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetSocketAddress
import java.util.concurrent.atomic.AtomicReference

/**
 * 信令 + 打洞端到端单测（P2P 规范 §11.2/§11.3 的本地回环版）。
 *
 * 只覆盖 direct_udp：CONNECT → PEER_WANTS → 双向 0xFF → 收发消息。
 */
class RelayE2ETest {

    private val relays = ArrayList<FakeRelayServer>()
    private val links = ArrayList<UdpLink>()

    @After
    fun tearDown() {
        for (l in links) try { l.close() } catch (_: Exception) {}
        for (r in relays) try { r.close() } catch (_: Exception) {}
        links.clear()
        relays.clear()
    }

    private fun relay(): FakeRelayServer = FakeRelayServer().start().also { relays.add(it) }

    private fun openLink(est: Established): UdpLink {
        val l = UdpLink(est.channel, est.peer)
        links.add(l)
        return l
    }

    @Test
    fun directPunchEstablishesP2pUdpLink() {
        val relay = relay()
        val room = 7
        val host = RelayClient.register(relay.address, room)
        assertTrue(host.tag > 0)

        val hostResult = AtomicReference<Pair<InetSocketAddress, Boolean>?>(null)
        val hostThread = Thread {
            val peer = host.waitPeer(5000)
            if (peer != null) {
                val ok = host.punch(peer, 2000)
                hostResult.set(peer to ok)
            }
        }.apply { isDaemon = true }
        hostThread.start()

        val est = RelayClient.connect(relay.address, room, punchTimeoutMs = 2000)
        hostThread.join(6000)
        val hr = hostResult.get()
        assertNotNull("host 应收到 PEER_WANTS", hr)
        assertTrue("双方 0xFF 探测应打通 direct_udp", hr!!.second)
        assertTrue("主控端应拿到 host 地址", est.peer.port > 0)

        // 两个 UdpLink 直连交换消息
        val hostLink = UdpLink(host.detachChannel(), hr.first)
        links.add(hostLink)
        val clientLink = openLink(est)
        val payload = ByteArray(20_000) { (it % 251).toByte() }
        hostLink.sendMessage(payload)
        val got = clientLink.readMessage(6000)
        assertNotNull(got)
        assertArrayEquals(payload, got)

        clientLink.sendMessage(byteArrayOf(9, 8, 7))
        val back = hostLink.readMessage(6000)
        assertNotNull(back)
        assertArrayEquals(byteArrayOf(9, 8, 7), back)
        host.close()
    }

    @Test
    fun connectToEmptyRoomReportsRoomEmpty() {
        val relay = relay()
        val e = assertThrows(RelayException::class.java) {
            RelayClient.connect(relay.address, 99, punchTimeoutMs = 500, tries = 1, perTryTimeoutMs = 500)
        }
        assertEquals(RelayErrorKind.ROOM_EMPTY, e.kind)
    }

    @Test
    fun connectToUnreachableRelayTimesOut() {
        // 拿一个刚关闭的端口：relay 无响应
        val tmp = FakeRelayServer().start()
        val deadAddr = tmp.address
        tmp.close()
        val e = assertThrows(RelayException::class.java) {
            RelayClient.connect(deadAddr, 1, punchTimeoutMs = 500, tries = 1, perTryTimeoutMs = 300)
        }
        assertEquals(RelayErrorKind.TIMEOUT, e.kind)
    }
}
