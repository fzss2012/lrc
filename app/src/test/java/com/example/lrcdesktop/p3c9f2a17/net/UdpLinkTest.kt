package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.nio.channels.DatagramChannel
import java.util.concurrent.atomic.AtomicBoolean

/**
 * 可靠 UDP 端到端单测（P2P 规范 §11.2）：回环收发、分片/重组、保活、死链、relay 信封。
 */
class UdpLinkTest {

    private val links = ArrayList<UdpLink>()
    private val sockets = ArrayList<DatagramSocket>()

    @After
    fun tearDown() {
        for (l in links) try { l.close() } catch (_: Exception) {}
        for (s in sockets) try { s.close() } catch (_: Exception) {}
        links.clear()
        sockets.clear()
    }

    private fun openChannel(): DatagramChannel {
        val ch = DatagramChannel.open()
        ch.bind(InetSocketAddress(InetAddress.getLoopbackAddress(), 0))
        ch.configureBlocking(false)
        return ch
    }

    /** 一对 loopback 上的 UdpLink。 */
    private fun directPair(): Pair<UdpLink, UdpLink> {
        val chA = openChannel()
        val chB = openChannel()
        val a = UdpLink(chA, chB.localAddress as InetSocketAddress, UdpMode.Direct)
        val b = UdpLink(chB, chA.localAddress as InetSocketAddress, UdpMode.Direct)
        links.add(a)
        links.add(b)
        return a to b
    }

    @Test
    fun deliversAssortedSizesInOrder() {
        val (a, b) = directPair()
        val sizes = listOf(1, 2, 1199, 1200, 1201, 5000, 65536, 1024 * 1024)
        for ((i, size) in sizes.withIndex()) {
            a.sendMessage(ByteArray(size) { ((it + i) % 256).toByte() })
        }
        for ((i, size) in sizes.withIndex()) {
            val got = b.readMessage(if (size >= 65536) 15000 else 5000)
            if (got == null) {
                val stacks = Thread.getAllStackTraces().entries
                    .filter { it.key.name == "udp-driver" }
                    .joinToString("\n") { e -> "  " + e.key.name + " [" + e.key.state + "] " + e.value.take(8).joinToString(" <- ") { it.className + "." + it.methodName } }
                throw AssertionError(
                    "第 " + i + " 条（" + size + "B）超时；a.stats=" + a.stats() + " b.stats=" + b.stats() +
                        "\n a: " + a.debugCounters() + "\n b: " + b.debugCounters() + "\n b.recv: " + b.debugRecvPending() +
                        "\n drivers:\n" + stacks,
                )
            }
            assertEquals(size, got.size)
            assertEquals(((0 + i) % 256).toByte(), got[0])
            assertArrayEquals(ByteArray(size) { ((it + i) % 256).toByte() }, got)
        }
    }

    @Test
    fun deliversThousandMessagesInOrder() {
        val (a, b) = directPair()
        val count = 1000
        val writer = Thread {
            for (i in 0 until count) {
                val p = ByteArray(64)
                p[0] = (i and 0xff).toByte()
                p[1] = ((i ushr 8) and 0xff).toByte()
                a.sendMessage(p)
            }
        }
        writer.start()
        for (i in 0 until count) {
            val got = b.readMessage(5000) ?: throw AssertionError("第 " + i + " 条超时")
            assertEquals(i and 0xff, got[0].toInt() and 0xff)
            assertEquals((i ushr 8) and 0xff, got[1].toInt() and 0xff)
        }
        writer.join(5000)
    }

    @Test
    fun rejectEmptyAndOversized() {
        val (a, _) = directPair()
        assertThrows(IllegalArgumentException::class.java) { a.sendMessage(ByteArray(0)) }
        assertThrows(IllegalArgumentException::class.java) { a.sendMessage(ByteArray(UdpWire.MAX_MESSAGE + 1)) }
    }

    @Test
    fun readTimeoutReturnsNullAndKeepaliveKeepsLinkAlive() {
        val (_, b) = directPair()
        // 空闲 2.5 秒：PING 生效，readMessage 只返回 null，绝不能误判死链
        for (i in 0 until 5) {
            val msg = b.readMessage(500)
            assertNull("空闲期间不应有消息，也不应抛死链", msg)
        }
        assertNotNull(b.stats())
    }

    @Test
    fun peerGoneDetectedAsDeadAfterDeadAfterMs() {
        val (a, b) = directPair()
        a.close()
        links.remove(a)
        val start = System.currentTimeMillis()
        assertThrows(LinkDeadException::class.java) { b.readMessage(8000) }
        val cost = System.currentTimeMillis() - start
        assertTrue("死链判定应在约 6 秒内，实际 " + cost + "ms", cost in 4000..8000)
    }

    @Test
    fun statsReflectTraffic() {
        val (a, b) = directPair()
        a.sendMessage(ByteArray(10_000) { 1 })
        val got = b.readMessage(5000)
        assertNotNull(got)
        assertTrue(awaitTrue(3000) { (a.stats().inflight == 0) })
        val st = a.stats()
        assertTrue(st.amplification >= 0.0)
        assertTrue(st.retransmits >= 0)
        assertEquals(0, st.inflight)
    }

    @Test
    fun relayModeRoundtripThroughForwarder() {
        // 用本地转发器模拟 relay：剥 0x10 信封，按房间语义转给另一端（0x90 信封）
        val forwarder = DatagramSocket(0, InetAddress.getLoopbackAddress())
        sockets.add(forwarder)
        val relayAddr = InetSocketAddress(InetAddress.getLoopbackAddress(), forwarder.localPort)
        val peers = ArrayList<InetSocketAddress>()
        val running = AtomicBoolean(true)
        val fwd = Thread {
            val buf = ByteArray(2048)
            forwarder.soTimeout = 200
            while (running.get()) {
                try {
                    val pkt = DatagramPacket(buf, buf.size)
                    forwarder.receive(pkt)
                    val raw = pkt.data.copyOfRange(pkt.offset, pkt.offset + pkt.length)
                    val from = pkt.socketAddress as InetSocketAddress
                    synchronized(peers) {
                        if (peers.none { it == from }) peers.add(from)
                    }
                    if (raw.isEmpty() || raw[0] != UdpWire.TYPE_RELAY_OUT.toByte()) continue
                    val inner = raw.copyOfRange(5, raw.size)
                    val dst: InetSocketAddress?
                    synchronized(peers) {
                        dst = peers.firstOrNull { it != from }
                    }
                    if (dst == null) continue
                    val out = ByteArray(5 + inner.size)
                    out[0] = UdpWire.TYPE_RELAY_IN.toByte()
                    UdpWire.putU32(out, 1, 0)
                    System.arraycopy(inner, 0, out, 5, inner.size)
                    forwarder.send(DatagramPacket(out, out.size, dst))
                } catch (_: Exception) {
                }
            }
        }.apply { isDaemon = true }
        fwd.start()

        val chA = openChannel()
        val chB = openChannel()
        val relayModeA = UdpMode.Relay(relayAddr, 1, UdpWire.RELAY_DST_TAG_ROOM)
        val relayModeB = UdpMode.Relay(relayAddr, 2, UdpWire.RELAY_DST_TAG_ROOM)
        val a = UdpLink(chA, relayAddr, relayModeA)
        val b = UdpLink(chB, relayAddr, relayModeB)
        links.add(a)
        links.add(b)
        assertEquals(Path.RELAY_UDP, a.path)

        val payload = ByteArray(3000) { (it % 256).toByte() }
        a.sendMessage(payload)
        val got = b.readMessage(6000)
        assertNotNull("relay 模式应能收到消息", got)
        assertArrayEquals(payload, got)
        // b 的 ACK 也要经 relay 回到 a：a 的 inflight 应归零
        assertTrue(awaitTrue(5000) { a.stats().inflight == 0 })

        b.sendMessage(byteArrayOf(7, 8, 9))
        val back = a.readMessage(6000)
        assertNotNull(back)
        assertArrayEquals(byteArrayOf(7, 8, 9), back)

        running.set(false)
        fwd.join(1000)
    }

    @Test
    fun pathNames() {
        assertEquals("direct_udp", Path.DIRECT_UDP.wireName)
        assertEquals("relay_udp", Path.RELAY_UDP.wireName)
        assertEquals("tcp", Path.TCP.wireName)
        assertEquals(Path.DIRECT_UDP, Path.of(UdpMode.Direct))
        assertEquals(Path.RELAY_UDP, Path.of(UdpMode.Relay(InetSocketAddress("127.0.0.1", 1), 0, 0)))
    }

    /**
     * 10% 丢包 + 20% 乱序仍按序交付全部消息（P2P 规范 §11.2 的回环可靠性用例）。
     * 中间用一个本地代理模拟弱网：随机丢包，并随机把包压后一拍制造乱序。
     */
    @Test
    fun tenPercentLossAndReorderStillDeliversInOrder() {
        val chA = openChannel()
        val chB = openChannel()
        val aAddr = chA.localAddress as InetSocketAddress
        val bAddr = chB.localAddress as InetSocketAddress
        val proxyA = DatagramSocket(0, InetAddress.getLoopbackAddress())
        val proxyB = DatagramSocket(0, InetAddress.getLoopbackAddress())
        sockets.add(proxyA)
        sockets.add(proxyB)
        val proxyAAddr = InetSocketAddress(InetAddress.getLoopbackAddress(), proxyA.localPort)
        val proxyBAddr = InetSocketAddress(InetAddress.getLoopbackAddress(), proxyB.localPort)
        val running = AtomicBoolean(true)
        val random = java.util.Random(42)
        val dropped = java.util.concurrent.atomic.AtomicInteger(0)

        fun spin(from: DatagramSocket, to: InetSocketAddress) {
            Thread {
                from.soTimeout = 200
                val held = ArrayList<ByteArray>()
                val buf = ByteArray(4096)
                while (running.get()) {
                    try {
                        val pkt = DatagramPacket(buf, buf.size)
                        from.receive(pkt)
                        val data = pkt.data.copyOfRange(pkt.offset, pkt.offset + pkt.length)
                        // 先冲刷上一拍被压后的包（制造乱序）
                        for (h in held) from.send(DatagramPacket(h, h.size, to))
                        held.clear()
                        if (random.nextInt(100) < 10) { // 10% 丢包
                            dropped.incrementAndGet()
                            continue
                        }
                        if (random.nextInt(100) < 20) { // 20% 乱序：压到下一拍再发
                            held.add(data)
                        } else {
                            from.send(DatagramPacket(data, data.size, to))
                        }
                    } catch (_: Exception) {
                    }
                }
            }.apply { isDaemon = true }.start()
        }
        spin(proxyA, bAddr)
        spin(proxyB, aAddr)

        val a = UdpLink(chA, proxyAAddr, UdpMode.Direct) // a 的包发到 proxyA，由它转给 b
        val b = UdpLink(chB, proxyBAddr, UdpMode.Direct) // b 的包发到 proxyB，由它转给 a
        links.add(a)
        links.add(b)

        val count = 150
        val writer = Thread {
            for (i in 0 until count) {
                val payload = ByteArray(1500)
                payload[0] = (i and 0xff).toByte()
                payload[1] = ((i ushr 8) and 0xff).toByte()
                a.sendMessage(payload)
            }
        }.apply { isDaemon = true }
        writer.start()

        for (i in 0 until count) {
            val got = b.readMessage(15000) ?: throw AssertionError("第 " + i + " 条在 10% 丢包下超时（已丢 " + dropped.get() + " 个数据报）")
            assertEquals(i and 0xff, got[0].toInt() and 0xff)
            assertEquals((i ushr 8) and 0xff, got[1].toInt() and 0xff)
            assertEquals(1500, got.size)
        }
        writer.join(5000)
        assertTrue("代理应真的丢弃过数据报（sanity）", dropped.get() > 0)
        running.set(false)
    }
}
