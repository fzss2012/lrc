package com.example.lrcdesktop.p3c9f2a17.net

import java.net.InetAddress
import java.net.InetSocketAddress
import java.nio.channels.DatagramChannel

/** 测试用一对 loopback 上的 P2P 直连链路（不经过 relay）。 */
class LoopbackUdpPair : AutoCloseable {
    private val chA: DatagramChannel = open()
    private val chB: DatagramChannel = open()

    val a: UdpLink = UdpLink(chA, chB.localAddress as InetSocketAddress)
    val b: UdpLink = UdpLink(chB, chA.localAddress as InetSocketAddress)

    private fun open(): DatagramChannel {
        val ch = DatagramChannel.open()
        ch.bind(InetSocketAddress(InetAddress.getLoopbackAddress(), 0))
        return ch
    }

    override fun close() {
        try { a.close() } catch (_: Exception) {}
        try { b.close() } catch (_: Exception) {}
        try { chA.close() } catch (_: Exception) {}
        try { chB.close() } catch (_: Exception) {}
    }
}
