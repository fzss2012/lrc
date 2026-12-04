package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.DataInputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/** TCP Link：4 字节小端长度前缀收发（P2P 规范 §4.1 / §11）。 */
class TcpLinkTest {

    private val servers = ArrayList<ServerSocket>()
    private val links = ArrayList<TcpLink>()

    @After
    fun tearDown() {
        for (l in links) try { l.close() } catch (_: Exception) {}
        for (s in servers) try { s.close() } catch (_: Exception) {}
        links.clear()
        servers.clear()
    }

    private fun startServer(handler: (Socket) -> Unit): ServerSocket {
        val ss = ServerSocket(0, 4, InetAddress.getLoopbackAddress())
        servers.add(ss)
        Thread {
            try {
                val s = ss.accept()
                handler(s)
            } catch (_: Exception) {
            }
        }.apply { isDaemon = true }.start()
        return ss
    }

    private fun loopbackRead(s: Socket): ByteArray {
        val input = DataInputStream(s.getInputStream())
        val n = input.readInt().let { Integer.reverseBytes(it) } // 小端长度
        val buf = ByteArray(n)
        input.readFully(buf)
        return buf
    }

    private fun loopbackWrite(s: Socket, payload: ByteArray) {
        val out: OutputStream = s.getOutputStream()
        val n = payload.size
        out.write(byteArrayOf((n and 0xff).toByte(), ((n ushr 8) and 0xff).toByte(), ((n ushr 16) and 0xff).toByte(), ((n ushr 24) and 0xff).toByte()))
        out.write(payload)
        out.flush()
    }

    @Test
    fun echoRoundtripWithFrameBoundaries() {
        val ss = startServer { sock ->
            try {
                while (true) {
                    val msg = loopbackRead(sock)
                    loopbackWrite(sock, msg)
                }
            } catch (_: Exception) {
            }
        }
        val link = TcpLink.connect("127.0.0.1", ss.localPort, 2000)
        links.add(link)
        val payloads = listOf(
            byteArrayOf(1),
            ByteArray(1200) { (it % 256).toByte() },
            ByteArray(70_000) { (it * 31 % 256).toByte() },
        )
        for (p in payloads) {
            link.sendMessage(p)
            val got = link.readMessage(2000)!!
            assertArrayEquals(p, got)
        }
    }

    @Test
    fun readTimeoutReturnsNull() {
        val ss = startServer { Thread.sleep(3000) }
        val link = TcpLink.connect("127.0.0.1", ss.localPort, 2000)
        links.add(link)
        val start = System.currentTimeMillis()
        val msg = link.readMessage(300)
        val cost = System.currentTimeMillis() - start
        assertNull(msg)
        assertTrue("读超时应约 300ms，实际 " + cost, cost in 150..1500)
    }

    @Test
    fun eofThrowsLinkDead() {
        val accepted = CountDownLatch(1)
        val ss = startServer { sock ->
            accepted.countDown()
            Thread.sleep(150)
            sock.close()
        }
        val link = TcpLink.connect("127.0.0.1", ss.localPort, 2000)
        links.add(link)
        assertTrue(accepted.await(2, TimeUnit.SECONDS))
        assertThrows(LinkDeadException::class.java) { link.readMessage(3000) }
    }

    @Test
    fun statsIsNullForTcp() {
        val ss = startServer { Thread.sleep(1000) }
        val link = TcpLink.connect("127.0.0.1", ss.localPort, 2000)
        links.add(link)
        assertNull(link.stats())
        assertEquals(Path.TCP, link.path)
    }

    @Test
    fun connectFailsToClosedPort() {
        val ss = ServerSocket(0, 1, InetAddress.getLoopbackAddress())
        val port = ss.localPort
        ss.close()
        assertThrows(LinkException::class.java) { TcpLink.connect("127.0.0.1", port, 500) }
    }

    @Test
    fun probeDetectsReachableAndClosed() {
        val ss = startServer { sock -> sock.close() }
        assertTrue(TcpLink.probe("127.0.0.1", ss.localPort, 500))
        val closed = ServerSocket(0, 1, InetAddress.getLoopbackAddress())
        val port = closed.localPort
        closed.close()
        assertTrue(!TcpLink.probe("127.0.0.1", port, 200))
    }

    @Test
    fun concurrentSendsKeepFrameBoundaries() {
        val received = AtomicReference<Int>()
        val ss = startServer { sock ->
            val input = DataInputStream(sock.getInputStream())
            var count = 0
            try {
                while (count < 100) {
                    val n = Integer.reverseBytes(input.readInt())
                    val buf = ByteArray(n)
                    input.readFully(buf)
                    count++
                }
            } catch (_: Exception) {
            }
            received.set(count)
        }
        val link = TcpLink.connect("127.0.0.1", ss.localPort, 2000)
        links.add(link)
        val threads = (0 until 4).map { t ->
            Thread {
                for (i in 0 until 25) link.sendMessage(ByteArray(100 + i) { (t + it).toByte() })
            }
        }
        for (t in threads) t.start()
        for (t in threads) t.join(3000)
        assertTrue(awaitTrue(3000) { (received.get() ?: 0) == 100 })
    }
}
