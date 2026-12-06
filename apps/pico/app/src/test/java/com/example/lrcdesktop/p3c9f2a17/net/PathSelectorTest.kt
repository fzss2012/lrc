package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.atomic.AtomicBoolean

/** P2P 直连选择：只允许打洞成功，没有任何降级路径。 */
class PathSelectorTest {

    private val relays = ArrayList<FakeRelayServer>()
    private val links = ArrayList<Link>()
    private val hosts = ArrayList<HostSession>()

    @After
    fun tearDown() {
        for (l in links) try { l.close() } catch (_: Exception) {}
        for (h in hosts) try { h.close() } catch (_: Exception) {}
        for (r in relays) try { r.close() } catch (_: Exception) {}
    }

    private fun relay(): FakeRelayServer = FakeRelayServer().start().also { relays.add(it) }

    private fun signal(r: FakeRelayServer): String = r.address.hostString + ":" + r.address.port

    @Test
    fun directPunchSucceeds() {
        val relay = relay()
        val room = 31
        val host = RelayClient.register(relay.address, room)
        hosts.add(host)
        val hostPunched = AtomicBoolean(false)
        val hostThread = Thread {
            val peer = host.waitPeer(5000) ?: return@Thread
            hostPunched.set(host.punch(peer, 2000))
        }.apply { isDaemon = true }
        hostThread.start()

        val link = PathSelector(Endpoint(signal(relay), room)).connect()
        links.add(link)
        hostThread.join(5000)

        assertTrue("host 侧应打洞成功", hostPunched.get())
        assertEquals(Path.DIRECT_UDP, link.path)
        assertNotNull(link.stats())
    }

    @Test
    fun roomEmptyFails() {
        val relay = relay()
        assertThrows(LinkException::class.java) {
            PathSelector(Endpoint(signal(relay), 99)).connect()
        }
    }

    @Test
    fun invalidSignalFails() {
        assertThrows(LinkException::class.java) {
            PathSelector(Endpoint("no-port", 1)).connect()
        }
    }

    @Test
    fun missingSignalFails() {
        assertThrows(LinkException::class.java) {
            PathSelector(Endpoint("", 1)).connect()
        }
    }

    @Test
    fun endpointSignalParsing() {
        val ep = Endpoint("10.0.2.2:7801", 3)
        assertEquals(7801, ep.signalAddress()!!.port)
        assertNull(Endpoint("", 1).signalAddress())
        assertNull(Endpoint("no-port", 1).signalAddress())
        assertNull(Endpoint("h:abc", 1).signalAddress())
        assertNull(Endpoint("h:0", 1).signalAddress())
        assertNull(Endpoint("h:70000", 1).signalAddress())
        assertNotNull(ep.toString())
    }

    private val java.net.InetSocketAddress.hostString: String
        get() = address.hostAddress ?: "127.0.0.1"
}
