package com.example.lrcdesktop.p3c9f2a17.net

import android.util.Log
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.OutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketException
import java.net.SocketTimeoutException

/**
 * TCP 传输：与现状完全一致——每条消息 = [u32 小端长度][消息体]。
 *
 * 读超时返回 null（对端一时没画面是正常现象）；EOF / 读错误抛 [LinkDeadException]。
 */
class TcpLink private constructor(private val socket: Socket) : Link {
    private val input = DataInputStream(BufferedInputStream(socket.getInputStream(), 64 * 1024))
    private val output: OutputStream = BufferedOutputStream(socket.getOutputStream(), 64 * 1024)
    private val writeLock = Any()

    @Volatile
    private var closed = false

    override val path: Path = Path.TCP

    override fun sendMessage(payload: ByteArray) {
        if (closed) return
        try {
            synchronized(writeLock) {
                val n = payload.size
                output.write(byteArrayOf((n and 0xff).toByte(), ((n ushr 8) and 0xff).toByte(), ((n ushr 16) and 0xff).toByte(), ((n ushr 24) and 0xff).toByte()))
                output.write(payload)
                output.flush()
            }
        } catch (e: Exception) {
            if (!closed) throw LinkDeadException("TCP 发送失败: " + (e.message ?: e.javaClass.simpleName))
        }
    }

    override fun readMessage(timeoutMs: Int): ByteArray? {
        if (closed) return null
        return try {
            socket.soTimeout = if (timeoutMs <= 0) 1 else timeoutMs
            val b0 = input.read()
            val b1 = input.read()
            val b2 = input.read()
            val b3 = input.read()
            if (b3 < 0) throw EOFException("连接已关闭")
            val len = b0 or (b1 shl 8) or (b2 shl 16) or (b3 shl 24)
            if (len < 0 || len > MAX_MESSAGE) throw LinkDeadException("非法帧长度 " + len)
            // 消息体对端已经写出（同一 socket 顺序），这里不再设读超时，避免半条消息超时后流状态错乱
            socket.soTimeout = 0
            val payload = ByteArray(len)
            input.readFully(payload)
            payload
        } catch (_: SocketTimeoutException) {
            null
        } catch (e: SocketException) {
            if (closed) null else throw LinkDeadException("TCP 连接断开: " + (e.message ?: "socket closed"))
        } catch (e: EOFException) {
            if (closed) null else throw LinkDeadException("对端关闭了连接")
        } catch (e: LinkDeadException) {
            throw e
        } catch (e: Exception) {
            if (closed) null else throw LinkDeadException("TCP 读取失败: " + (e.message ?: e.javaClass.simpleName))
        }
    }

    override fun stats(): LinkStats? = null

    override fun close() {
        closed = true
        try {
            socket.close()
        } catch (_: Exception) {
        }
    }

    companion object {
        private const val MAX_MESSAGE = 32 * 1024 * 1024

        /** 建立 TCP 连接（P2P 阶梯第 3 步 / 仅 TCP 模式）。 */
        fun connect(host: String, port: Int, timeoutMs: Int = 6000): TcpLink {
            val s = Socket()
            try {
                s.tcpNoDelay = true
                s.connect(InetSocketAddress(host, port), timeoutMs)
            } catch (e: Exception) {
                try {
                    s.close()
                } catch (_: Exception) {
                }
                throw LinkException("TCP 连接 " + host + ":" + port + " 失败: " + (e.message ?: e.javaClass.simpleName), e)
            }
            Log.i("lrc", "tcp link connected " + host + ":" + port)
            return TcpLink(s)
        }

        /** 同网段快速探测：300 ms 内能建立 TCP 说明局域网可直连（规范 §8.4 对策 2）。 */
        fun probe(host: String, port: Int, timeoutMs: Int): Boolean {
            val s = Socket()
            return try {
                s.connect(InetSocketAddress(host, port), timeoutMs)
                true
            } catch (_: Exception) {
                false
            } finally {
                try {
                    s.close()
                } catch (_: Exception) {
                }
            }
        }
    }
}
