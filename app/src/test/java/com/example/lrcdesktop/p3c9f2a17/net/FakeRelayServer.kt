package com.example.lrcdesktop.p3c9f2a17.net

import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * 测试用最小 relay：实现 REGISTER / CONNECT / KEEPALIVE / RELAY_OUT→RELAY_IN 的房间路由语义
 * （P2P 规范 §7.1 / §7.6）。只跑在 loopback 上。
 */
class FakeRelayServer : AutoCloseable {
    private val socket = DatagramSocket(0, InetAddress.getLoopbackAddress())
    private val running = AtomicBoolean(true)
    private val nextTag = AtomicInteger(0x1000)
    private val rooms = HashMap<Int, Room>()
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
                // 按房间路由：发给"房间里另一个"（dstTag=0 表示同房间另一端）
                var target: InetSocketAddress? = null
                for (room in rooms.values) {
                    val isHost = room.host?.addr == from
                    val isClient = room.client?.addr == from
                    if (isHost) target = room.client?.addr
                    if (isClient) target = room.host?.addr
                }
                val dst = target ?: return
                send(RelayMsg.RelayIn(0, msg.payload), dst)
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
