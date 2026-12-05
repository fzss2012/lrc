package com.example.lrcdesktop.p3c9f2a17.net

import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * 测试用最小 relay：实现 REGISTER / CONNECT / KEEPALIVE 的房间登记与地址交换。
 * （P2P 规范 §7.1 / §7.6）。只跑在 loopback 上。
 */
class FakeRelayServer : AutoCloseable {
    private val socket = DatagramSocket(0, InetAddress.getLoopbackAddress())
    private val running = AtomicBoolean(true)
    private val nextTag = AtomicInteger(0x1000)
    private val rooms = HashMap<Int, Room>()
    /** 统计真正转发过的媒体包，供测试断言"确实走了 relay"。 */
    val relayed = AtomicInteger(0)
    private val buf = ByteArray(65535)

    val address: InetSocketAddress get() = InetSocketAddress(InetAddress.getLoopbackAddress(), socket.localPort)

    private class Peer(val addr: InetSocketAddress, val tag: Int)

    private class Room {
        var host: Peer? = null
        var client: Peer? = null
    }

    private val thread = Thread({ loop() }, "fake-relay").apply { isDaemon = true }

    fun start(): FakeRelayServer {
        thread.start()
        return this
    }

    private fun loop() {
        socket.soTimeout = 100
        while (running.get()) {
            try {
                val pkt = DatagramPacket(buf, buf.size)
                socket.receive(pkt)
                val raw = pkt.data.copyOfRange(pkt.offset, pkt.offset + pkt.length)
                val from = pkt.socketAddress as InetSocketAddress
                val msg = try {
                    RelayMsg.decode(raw)
                } catch (_: Exception) {
                    null
                } ?: continue
                handle(msg, from)
            } catch (_: Exception) {
            }
        }
    }

    private fun send(msg: RelayMsg, to: InetSocketAddress) {
        try {
            val data = msg.encode()
            socket.send(DatagramPacket(data, data.size, to))
        } catch (_: Exception) {
        }
    }

    @Synchronized
    private fun handle(msg: RelayMsg, from: InetSocketAddress) {
        when (msg) {
            is RelayMsg.Register -> {
                val tag = nextTag.getAndIncrement()
                rooms.getOrPut(msg.room) { Room() }.host = Peer(from, tag)
                send(RelayMsg.RegisterOk(msg.room, tag), from)
            }
            is RelayMsg.Connect -> {
                val room = rooms[msg.room]
                val host = room?.host
                if (room == null || host == null) {
                    send(RelayMsg.RoomEmpty(msg.room), from)
                } else {
                    val tag = nextTag.getAndIncrement()
                    room.client = Peer(from, tag)
                    send(RelayMsg.ConnectOk(msg.room, tag, host.addr), from)
                    send(RelayMsg.PeerWants(msg.room, from), host.addr)
                }
            }
            is RelayMsg.Keepalive -> {
                rooms[msg.room]?.let { room ->
                    if (room.host?.tag == msg.tag) room.host = Peer(from, msg.tag)
                }
            }
            is RelayMsg.RelayOut -> {
                // 对齐真实 relay：dst_tag=0 时按"发送方所在房间的另一端"路由
                val room = rooms.values.firstOrNull { it.host?.addr == from || it.client?.addr == from }
                    ?: return
                val senderIsHost = room.host?.addr == from
                val other = if (senderIsHost) room.client else room.host
                val srcTag = if (senderIsHost) room.host!!.tag else room.client!!.tag
                if (other != null) {
                    relayed.incrementAndGet()
                    send(RelayMsg.RelayIn(srcTag, msg.payload), other.addr)
                }
            }
            else -> Unit
        }
    }

    override fun close() {
        running.set(false)
        socket.close()
        thread.join(500)
    }
}
