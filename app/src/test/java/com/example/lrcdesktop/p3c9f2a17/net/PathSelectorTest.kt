package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress
import java.net.ServerSocket

/** 路径阶梯与路径记忆（P2P 规范 §8）。 */
class PathSelectorTest {

    private val servers = ArrayList<ServerSocket>()
    private val relays = ArrayList<FakeRelayServer>()
    private val links = ArrayList<Link>()

    @After
    fun tearDown() {
        for (l in links) try { l.close() } catch (_: Exception) {}
        for (s in servers) try { s.close() } catch (_: Exception) {}
        for (r in relays) try { r.close() } catch (_: Exception) {}
    }

    private fun tcpServer(): ServerSocket {
        val ss = ServerSocket(0, 8, InetAddress.getLoopbackAddress())
        servers.add(ss)
        Thread {
            while (!ss.isClosed) {
                try {
                    val s = ss.accept()
                    // 保持连接：路径选择阶段只验证能连上
                    Thread { try { s.getInputStream().read() } catch (_: Exception) {} }.apply { isDaemon = true }.start()
                } catch (_: Exception) {
                    return@Thread
                }
            }
        }.apply { isDaemon = true }.start()
        return ss
    }

    private fun relay(): FakeRelayServer = FakeRelayServer().start().also { relays.add(it) }

    private fun endpoint(port: Int, signal: String? = null, policy: PathPolicy = PathPolicy.AUTO, probe: Boolean = true) =
        Endpoint(host = "127.0.0.1", port = port, signal = signal, room = 1, policy = policy, preferLocalTcpProbe = probe, connectTimeoutMs = 2000)

    @Test
    fun tcpPolicyUsesTcpLink() {
        val ss = tcpServer()
        val mem = InMemoryPathMemory()
        val sel = PathSelector(endpoint(ss.localPort, policy = PathPolicy.TCP), mem).connect()
        links.add(sel.link)
        assertEquals(Path.TCP, sel.path)
        assertEquals(Path.TCP, mem.last())
    }

    @Test
    fun signalMissingFallsBackToTcp() {
        val ss = tcpServer()
        val sel = PathSelector(endpoint(ss.localPort, signal = null, policy = PathPolicy.AUTO), InMemoryPathMemory()).connect()
        links.add(sel.link)
        assertEquals(Path.TCP, sel.path)
    }

    @Test
    fun autoProbeHitsLocalTcpBeforeP2pLadder() {
        val ss = tcpServer()
        val relay = relay()
        val mem = InMemoryPathMemory()
        val start = System.currentTimeMillis()
        val sel = PathSelector(endpoint(ss.localPort, signal = relay.address.hostString + ":" + relay.address.port), mem).connect()
        val cost = System.currentTimeMillis() - start
        links.add(sel.link)
        assertEquals(Path.TCP, sel.path)
        assertTrue("本地 TCP 探测应跳过 11 秒 P2P 阶梯，实际 " + cost + "ms", cost < 2000)
    }

    @Test
    fun autoFallsBackToTcpWhenRelayRoomEmpty() {
        val ss = tcpServer()
        val relay = relay()
        val ep = endpoint(ss.localPort, signal = relay.address.hostString + ":" + relay.address.port, probe = false)
        val sel = PathSelector(ep, InMemoryPathMemory()).connect()
        links.add(sel.link)
        assertEquals("relay 房间无人时应回退 tcp", Path.TCP, sel.path)
    }

    @Test
    fun relayPolicySelectsRelayWithoutPunching() {
        val relay = relay()
        val room = 21
        val host = RelayClient.register(relay.address, room)
        // 让 host 保持 KEEPALIVE（同时把 room 记录稳定下来）
        val hostThread = Thread { host.waitPeer(4000) }.apply { isDaemon = true }
        hostThread.start()

        val ep = Endpoint(host = "127.0.0.1", port = 1, signal = relay.address.hostString + ":" + relay.address.port, room = room, policy = PathPolicy.RELAY, preferLocalTcpProbe = false)
        val mem = InMemoryPathMemory()
        val sel = PathSelector(ep, mem).connect()
        links.add(sel.link)
        assertEquals(Path.RELAY_UDP, sel.path)
        assertEquals(Path.RELAY_UDP, mem.last())
        hostThread.join(5000)
        host.close()
    }

    @Test
    fun directPolicyFailsWhenRoomEmpty() {
        val relay = relay()
        val ep = Endpoint(host = "127.0.0.1", port = 1, signal = relay.address.hostString + ":" + relay.address.port, room = 5, policy = PathPolicy.DIRECT, preferLocalTcpProbe = false)
        assertThrows(LinkException::class.java) { PathSelector(ep, InMemoryPathMemory()).connect() }
    }

    @Test
    fun rememberedTcpPathIsTriedFirst() {
        val ss = tcpServer()
        val relay = relay()
        val room = 22
        val host = RelayClient.register(relay.address, room)
        val hostThread = Thread { host.waitPeer(3000) }.apply { isDaemon = true }
        hostThread.start()
        val ep = Endpoint(host = "127.0.0.1", port = ss.localPort, signal = relay.address.hostString + ":" + relay.address.port, room = room, policy = PathPolicy.AUTO, preferLocalTcpProbe = false)
        val mem = InMemoryPathMemory(Path.TCP)
        val sel = PathSelector(ep, mem).connect()
        links.add(sel.link)
        assertEquals("上次成功的是 tcp，应先尝试 tcp（规范 §8.2）", Path.TCP, sel.path)
        hostThread.join(4000)
        host.close()
    }

    @Test
    fun endpointSignalParsing() {
        val ep = Endpoint("10.0.2.2", 17802, signal = "10.0.2.2:7801", room = 3)
        assertEquals(7801, ep.signalAddress()!!.port)
        assertNull(Endpoint("h", 1, signal = "").signalAddress())
        assertNull(Endpoint("h", 1, signal = "no-port").signalAddress())
        assertNull(Endpoint("h", 1, signal = "h:abc").signalAddress())
        assertNull(Endpoint("h", 1, signal = "h:0").signalAddress())
        assertNull(Endpoint("h", 1, signal = "h:70000").signalAddress())
        assertNotNull(ep.toString())
    }

    @Test
    fun policyParsing() {
        assertEquals(PathPolicy.AUTO, PathPolicy.fromWire("auto"))
        assertEquals(PathPolicy.RELAY, PathPolicy.fromWire("RELAY"))
        assertEquals(PathPolicy.TCP, PathPolicy.fromWire("tcp"))
        assertEquals(PathPolicy.AUTO, PathPolicy.fromWire("nonsense"))
        assertTrue(PathPolicy.AUTO.udpEnabled())
        assertTrue(PathPolicy.DIRECT.udpEnabled())
        assertTrue(PathPolicy.RELAY.udpEnabled())
        assertTrue(!PathPolicy.TCP.udpEnabled())
        assertTrue(!PathPolicy.OFF.udpEnabled())
        assertEquals(PathPolicy.AUTO, PathPolicy.fromWire(null))
    }

    private val java.net.InetSocketAddress.hostString: String
        get() = address.hostAddress ?: "127.0.0.1"
}
