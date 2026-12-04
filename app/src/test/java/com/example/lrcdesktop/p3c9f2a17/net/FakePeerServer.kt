package com.example.lrcdesktop.p3c9f2a17.net

import java.io.DataInputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean

/**
 * 伪造被控端（窗口模式规范 §10.2）：TCP 上完成握手，按脚本下发
 * WINDOW_LIST / CAPTURE_RECT / FULL 帧，并记录客户端发来的消息。
 */
class FakePeerServer(
    private val width: Int = 1920,
    private val height: Int = 1080,
    /** false：模拟不支持窗口模式的对端（不发 WINDOW_LIST） */
    private val noWindowList: Boolean = false,
    /** true：忽略 SELECT_WINDOW（测 3 秒超时提示） */
    private val ignoreSelectWindow: Boolean = false,
    /** true：握手后立刻发一个非法 CAPTURE_RECT（width=0） */
    private val sendBadCaptureRect: Boolean = false,
) : AutoCloseable {

    private val serverSocket = ServerSocket(0, 4, InetAddress.getLoopbackAddress())
    private val running = AtomicBoolean(true)
    private var socket: Socket? = null

    /** 客户端发来的消息（首字节是消息类型） */
    val received = CopyOnWriteArrayList<ByteArray>()

    /** 完整帧中的窗口列表帧数（用于断言） */
    val framesSent = java.util.concurrent.atomic.AtomicInteger(0)

    val port: Int get() = serverSocket.localPort

    private val thread = Thread({ run() }, "fake-peer").apply { isDaemon = true }

    fun start(): FakePeerServer {
        thread.start()
        return this
    }

    fun receivedTypes(): List<Int> = received.map { it[0].toInt() and 0xff }

    fun selectWindowIds(): List<Long> = received.filter { (it[0].toInt() and 0xff) == MsgType.SELECT_WINDOW }
        .map { readLeU32(it, 1) }

    private fun run() {
        try {
            val s = serverSocket.accept()
            socket = s
            val input = DataInputStream(s.getInputStream())
            val out: OutputStream = s.getOutputStream()

            // ---- 握手：ClientHello → ServerHello ----
            val hello = readFrame(input)!!
            require((hello[0].toInt() and 0xff) == MsgType.CLIENT_HELLO) { "期望 ClientHello" }
            val serverHello = ByteWriter()
            serverHello.u8(MsgType.SERVER_HELLO)
            serverHello.u16(1)
            serverHello.u32(width)
            serverHello.u32(height)
            serverHello.u16(0)
            serverHello.bytes(ByteArray(16) { 0x5A })
            writeFrame(out, serverHello.toByteArray())

            val auth = readFrame(input)!!
            require((auth[0].toInt() and 0xff) == MsgType.AUTH_REQUEST) { "期望 AuthRequest" }
            val authResult = ByteWriter()
            authResult.u8(MsgType.AUTH_RESULT)
            authResult.bool(true)
            authResult.u8(AuthReason.OK)
            writeFrame(out, authResult.toByteArray())

            // ---- 窗口模式能力 ----
            if (noWindowList) {
                // 不发 WINDOW_LIST：客户端应在 1 秒后判定不支持
            } else {
                sendWindowList(out)
            }
            if (sendBadCaptureRect) {
                sendCaptureRect(out, 0, 0, 0, 600, CaptureRectInfo.REASON_SWITCH)
            }

            // ---- 消息循环 ----
            while (running.get()) {
                val msg = readFrame(input) ?: break
                received.add(msg)
                when (msg[0].toInt() and 0xff) {
                    MsgType.SELECT_WINDOW -> {
                        if (ignoreSelectWindow) continue
                        val id = readLeU32(msg, 1)
                        when (id) {
                            WindowTopic.REFRESH -> sendWindowList(out)
                            WindowTopic.DESKTOP -> {
                                sendCaptureRect(out, 0, 0, width, height, CaptureRectInfo.REASON_DESKTOP)
                                sendFrame(out, 0)
                            }
                            else -> {
                                sendCaptureRect(out, 10, 20, WINDOW_W, WINDOW_H, CaptureRectInfo.REASON_SWITCH)
                                sendFrame(out, id)
                            }
                        }
                    }
                    MsgType.REQUEST_FULL -> {
                        // 幂等兜底：按当前视口重发一帧（seqHint=0 表示桌面视口）
                        sendFrame(out, 0)
                    }
                    else -> Unit
                }
            }
        } catch (_: Exception) {
        }
    }

    private fun sendWindowList(out: OutputStream) {
        val w = ByteWriter()
        w.u8(MsgType.WINDOW_LIST)
        w.u8(2)
        addWindow(w, 100, 10, 20, WINDOW_W, WINDOW_H, WindowFlags.FOCUSED, "记事本 — 无标题")
        addWindow(w, 200, 300, 40, 1280, 720, WindowFlags.MINIMIZED, "浏览器")
        writeFrame(out, w.toByteArray())
    }

    private fun addWindow(w: ByteWriter, id: Int, x: Int, y: Int, ww: Int, hh: Int, flags: Int, title: String) {
        w.u32(id)
        w.i32(x)
        w.i32(y)
        w.u32(ww)
        w.u32(hh)
        w.u8(flags)
        val bytes = title.toByteArray(Charsets.UTF_8)
        w.u16(bytes.size)
        w.bytes(bytes)
    }

    private fun sendCaptureRect(out: OutputStream, ox: Int, oy: Int, w: Int, h: Int, reason: Int) {
        val b = ByteWriter()
        b.u8(MsgType.CAPTURE_RECT)
        b.i32(ox)
        b.i32(oy)
        b.u32(w)
        b.u32(h)
        b.u8(reason)
        writeFrame(out, b.toByteArray())
    }

    /** 发一帧：窗口视口用 4×3 个 16px 块（刚好 64×48），桌面视口只发 2×2 个块（测试不做整屏拷贝）。 */
    private fun sendFrame(out: OutputStream, seqHint: Long) {
        val w = ByteWriter()
        val blockSize: Int
        val bx: Int
        val by: Int
        if (seqHint == 0L) {
            blockSize = 64
            bx = 2
            by = 2
        } else {
            blockSize = 16
            bx = 4
            by = 3
        }
        val entryData = ByteArray(blockSize * blockSize * 4) { (it % 251).toByte() }
        w.u8(MsgType.VIDEO_FRAME)
        w.u32(framesSent.incrementAndGet())
        w.u8(FrameFlags.FULL)
        w.u32(0)
        w.u16(blockSize)
        w.u16(bx)
        w.u16(by)
        w.u16(bx * by)
        for (i in 0 until bx * by) {
            w.u32(i)
            w.u8(CodecTag.RAW)
            w.u32(entryData.size)
            w.bytes(entryData)
        }
        writeFrame(out, w.toByteArray())
    }

    private fun readFrame(input: DataInputStream): ByteArray? {
        val b0 = input.read()
        if (b0 < 0) return null
        val b1 = input.read()
        val b2 = input.read()
        val b3 = input.read()
        if (b3 < 0) return null
        val len = b0 or (b1 shl 8) or (b2 shl 16) or (b3 shl 24)
        val buf = ByteArray(len)
        input.readFully(buf)
        return buf
    }

    private fun writeFrame(out: OutputStream, payload: ByteArray) {
        val n = payload.size
        out.write(byteArrayOf((n and 0xff).toByte(), ((n ushr 8) and 0xff).toByte(), ((n ushr 16) and 0xff).toByte(), ((n ushr 24) and 0xff).toByte()))
        out.write(payload)
        out.flush()
    }

    override fun close() {
        running.set(false)
        try { socket?.close() } catch (_: Exception) {}
        try { serverSocket.close() } catch (_: Exception) {}
        thread.join(500)
    }

    companion object {
        const val WINDOW_W = 64
        const val WINDOW_H = 48

        /** 消息层是小端（与可靠 UDP 的大端相反，规范 §5）。 */
        fun readLeU32(b: ByteArray, off: Int): Long =
            ((b[off].toLong() and 0xff) or ((b[off + 1].toLong() and 0xff) shl 8) or
                ((b[off + 2].toLong() and 0xff) shl 16) or ((b[off + 3].toLong() and 0xff) shl 24))
    }
}
