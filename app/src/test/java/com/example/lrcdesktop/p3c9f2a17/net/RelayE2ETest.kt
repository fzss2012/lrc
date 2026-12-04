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
 * relay 信令 + 打洞 + relay 转发端到端单测（P2P 规范 §11.2/§11.3 的本地回环版）。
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
        val l = UdpLink(est.channel, est.connPeer(), est.mode)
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
        assertTrue("主控端打洞应成功", est.mode is UdpMode.Direct)
        assertEquals(Path.DIRECT_UDP, Path.of(est.mode))
        assertNotNull("主控端应拿到 host 公网地址", est.directPeer)

        // 两个 UdpLink 直连交换消息
        val hostLink = openLink(Established(host.detachChannel(), hr.first, UdpMode.Direct, hr.first))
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
    }

    @Test
    fun relayModeForwardsMediaThroughRelay() {
        val relay = relay()
        val room = 11
        val host = RelayClient.register(relay.address, room)
        val hostPeer = AtomicReference<InetSocketAddress?>(null)
        val hostThread = Thread {
            hostPeer.set(host.waitPeer(5000))
        }.apply { isDaemon = true }
        hostThread.start()

        // punchTimeout=0：跳过打洞，直接判定 relay（--p2p relay）
        val est = RelayClient.connect(relay.address, room, punchTimeoutMs = 0)
        assertTrue(est.mode is UdpMode.Relay)
        assertEquals(Path.RELAY_UDP, Path.of(est.mode))
        hostThread.join(6000)
        assertNotNull("host 应收到 PEER_WANTS", hostPeer.get())

        val hostRelay = UdpMode.Relay(relay.address, host.tag, UdpWire.RELAY_DST_TAG_ROOM)
        val hostEst = Established(host.detachChannel(), relay.address, hostRelay, null)
        val hostLink = openLink(hostEst)
        val clientLink = openLink(est)

        val payload = ByteArray(5000) { (it * 7 % 256).toByte() }
        hostLink.sendMessage(payload)
        val got = clientLink.readMessage(6000)
        assertNotNull("relay 模式应收到转发消息", got)
        assertArrayEquals(payload, got)

        // 反向 + ACK 都要经 relay 回来
        clientLink.sendMessage(byteArrayOf(1, 2, 3, 4))
        val back = hostLink.readMessage(6000)
        assertNotNull(back)
        assertArrayEquals(byteArrayOf(1, 2, 3, 4), back)
        assertTrue("ACK 应经 relay 回到发送方", awaitTrue(5000) { hostLink.stats().inflight == 0 })
    }

    @Test
    fun connectToEmptyRoomReportsRoomEmpty() {
        val relay = relay()
        val e = assertThrows(RelayException::class.java) {
            RelayClient.connect(relay.address, 99, punchTimeoutMs = 0, tries = 1, perTryTimeoutMs = 500)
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
            RelayClient.connect(deadAddr, 1, punchTimeoutMs = 0, tries = 1, perTryTimeoutMs = 300)
        }
        assertEquals(RelayErrorKind.TIMEOUT, e.kind)
    }
}
