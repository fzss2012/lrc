package com.example.lrcdesktop.p3c9f2a17.net

/** 线格式常量，对应 D:\lrc\crates\lrc-proto\src\message.rs。 */
object MsgType {
    const val CLIENT_HELLO = 0x01
    const val SERVER_HELLO = 0x02
    const val AUTH_REQUEST = 0x03
    const val AUTH_RESULT = 0x04
    const val SESSION_HELLO = 0x05
    const val HOST_PROOF = 0x06
    const val SESSION_ENDED = 0x07
    const val VIDEO_FRAME = 0x10
    const val CURSOR_SHAPE = 0x11
    const val CURSOR_POS = 0x12
    const val VIDEO_ACK = 0x13
    const val VIDEO_AU = 0x14
    const val AUDIO_FRAME = 0x15
    const val INPUT_EVENT = 0x20
    const val REQUEST_FULL = 0x30
    const val SELECT_DISPLAY = 0x31
    const val DISPLAY_LIST = 0x32
    const val WINDOW_LIST = 0x33
    const val SELECT_WINDOW = 0x34
    const val CAPTURE_RECT = 0x35
    const val FRAME_RATE = 0x36
    const val PING = 0x40
    const val PONG = 0x41
}

object CodecTag {
    const val LOSSLESS = 0
    const val JPEG = 1
    const val RAW = 2
    const val H264 = 3
    const val HEVC = 4
}

object FrameFlags {
    const val FULL = 1
    const val KEY = 1 shl 1
}

object AuthReason {
    const val OK = 0
    const val BAD_PASSWORD = 1
    const val VERSION_MISMATCH = 2
    const val RATE_LIMITED = 3
    const val SERVER_UNAVAILABLE = 4

    fun text(reason: Int): String = when (reason) {
        OK -> "成功"
        BAD_PASSWORD -> "密码错误"
        VERSION_MISMATCH -> "协议版本不匹配"
        RATE_LIMITED -> "尝试过于频繁"
        SERVER_UNAVAILABLE -> "被控端当前不可用"
        else -> "未知原因($reason)"
    }
}

/** 会话路由：标签 ↔ 路由字节（lrc-proto SessionRoute）。 */
object SessionRoute {
    const val DIRECT_UDP = 0
    const val RELAY_UDP = 1
    const val TCP = 2
    const val TUNNEL = 3

    fun label(route: Int): String = when (route) {
        DIRECT_UDP -> "direct_udp"
        RELAY_UDP -> "relay_udp"
        TCP -> "tcp"
        TUNNEL -> "ssh_tunnel"
        else -> "direct_udp"
    }

    fun of(label: String): Int = when (label) {
        "direct_udp" -> DIRECT_UDP
        "relay_udp" -> RELAY_UDP
        "tcp" -> TCP
        "ssh_tunnel", "tunnel" -> TUNNEL
        else -> DIRECT_UDP
    }
}

/** 窗口列表条目 flags（窗口模式规范 §5.2）。 */
object WindowFlags {
    const val FOCUSED = 1
    const val MINIMIZED = 1 shl 1
    const val TOPMOST = 1 shl 2

    /** 跨显示器：规范 §5.2 允许对端标出来并禁用选择。 */
    const val CROSS_DISPLAY = 1 shl 3
}

/** 窗口模式中的保留 id 与边界（规范 §2 / §5.2 / §9）。 */
object WindowTopic {
    /** 整桌面（回到桌面模式） */
    const val DESKTOP = 0L

    /** 刷新列表哨兵（SELECT_WINDOW 用） */
    const val REFRESH = 0xFFFFFFFFL

    const val MAX_COUNT = 64
    const val MAX_TITLE_BYTES = 120

    /** 合法视口尺寸上界（规范 §9：0 或 > 16384 视为非法，忽略消息） */
    const val MAX_VIEWPORT = 16384
}

/** 被控端可投送的一个窗口（WINDOW_LIST 记录，规范 §5.2）。 */
class WindowInfo(
    /** 窗口句柄派生值；会话内稳定。0 保留表示整桌面。 */
    val id: Long,
    val x: Int,
    val y: Int,
    val width: Int,
    val height: Int,
    val flags: Int,
    val title: String,
) {
    val isFocused: Boolean get() = flags and WindowFlags.FOCUSED != 0
    val isMinimized: Boolean get() = flags and WindowFlags.MINIMIZED != 0
    val isTopmost: Boolean get() = flags and WindowFlags.TOPMOST != 0
    val isCrossDisplay: Boolean get() = flags and WindowFlags.CROSS_DISPLAY != 0

    /** 跨显示器窗口不可选（对端无法用单矩形裁剪；规范 §5.2 / §9）。 */
    val selectable: Boolean get() = !isCrossDisplay

    override fun toString(): String = "WindowInfo(id=$id, ${width}x${height} @$x,$y, flags=$flags, title=$title)"
}

/** 帧空间变更通知（CAPTURE_RECT，规范 §5.4）。 */
class CaptureRectInfo(
    /** 窗口在屏幕上的左上角；只对诊断/日志有意义，客户端不参与绘制。 */
    val originX: Int,
    val originY: Int,
    /** 新的帧空间宽高（物理像素）。 */
    val width: Int,
    val height: Int,
    val reason: Int,
) {
    val isValid: Boolean get() = width in 1..WindowTopic.MAX_VIEWPORT && height in 1..WindowTopic.MAX_VIEWPORT

    fun reasonText(): String = when (reason) {
        REASON_SWITCH -> "切换窗口"
        REASON_MOVE -> "移动"
        REASON_RESIZE -> "缩放"
        REASON_DESKTOP -> "回桌面"
        else -> "其他"
    }

    companion object {
        const val REASON_SWITCH = 0
        const val REASON_MOVE = 1
        const val REASON_RESIZE = 2
        const val REASON_DESKTOP = 3
        const val REASON_OTHER = 4
    }
}

class ServerHello(
    val version: Int,
    val width: Int,
    val height: Int,
    val rotation: Int,
    val nonceS: ByteArray,
)

class DisplayInfo(
    val index: Int,
    val width: Int,
    val height: Int,
    val originX: Int,
    val originY: Int,
    val primary: Boolean,
)

class BlockEntry(val idx: Int, val codec: Int, val data: ByteArray)

class VideoFrame(
    val seq: Int,
    val flags: Int,
    val baseSeq: Int,
    val blockSize: Int,
    val blocksX: Int,
    val blocksY: Int,
    val entries: List<BlockEntry>,
) {
    val isFull: Boolean get() = flags and FrameFlags.FULL != 0
    val blockCount: Int get() = blocksX * blocksY
}

class VideoAu(
    val tsMs: Int,
    val seq: Int,
    val codec: Int,
    val flags: Int,
    val data: ByteArray,
)

sealed class Incoming {
    class Hello(val hello: ServerHello) : Incoming()
    /** 被控端证明（0x06）：账号会话模式下先于 AuthRequest 下发。 */
    class Proof(val tag: ByteArray) : Incoming()
    class Auth(val ok: Boolean, val reason: Int) : Incoming()
    class Displays(val list: List<DisplayInfo>) : Incoming()

    /** 窗口列表（WINDOW_LIST）：收到即证明对端支持窗口模式。 */
    class Windows(val list: List<WindowInfo>) : Incoming()

    /** 帧空间变更（CAPTURE_RECT）：客户端必须按新尺寸重建 [ScreenBuffer] 视口。 */
    class CaptureRect(val rect: CaptureRectInfo) : Incoming()
    class Frame(val frame: VideoFrame) : Incoming()
    class Au(val au: VideoAu) : Incoming()
    class CursorPos(val x: Int, val y: Int, val visible: Boolean) : Incoming()
    class CursorShape(val width: Int, val height: Int) : Incoming()
    class Ping(val tsMs: Long) : Incoming()
    class Pong(val tsMs: Long) : Incoming()
    object SessionEnded : Incoming()
    class Unknown(val type: Int) : Incoming()
}

object Proto {
    /** 解码一条 payload（首字节是消息类型）。 */
    fun parse(payload: ByteArray): Incoming {
        val r = ByteReader(payload)
        return when (val type = r.u8()) {
            MsgType.SERVER_HELLO -> Incoming.Hello(
                ServerHello(
                    version = r.u16(),
                    width = r.u32(),
                    height = r.u32(),
                    rotation = r.u16(),
                    nonceS = r.bytes(16),
                ),
            )
            MsgType.HOST_PROOF -> Incoming.Proof(r.bytes(32))
            MsgType.AUTH_RESULT -> Incoming.Auth(r.bool(), r.u8())
            MsgType.DISPLAY_LIST -> {
                val n = r.u8()
                val list = ArrayList<DisplayInfo>(n)
                for (i in 0 until n) {
                    list.add(
                        DisplayInfo(
                            index = r.u8(),
                            width = r.u32(),
                            height = r.u32(),
                            originX = r.i32(),
                            originY = r.i32(),
                            primary = r.bool(),
                        ),
                    )
                }
                Incoming.Displays(list)
            }
            MsgType.VIDEO_FRAME -> {
                val seq = r.u32()
                val flags = r.u8()
                val baseSeq = r.u32()
                val blockSize = r.u16()
                val blocksX = r.u16()
                val blocksY = r.u16()
                val count = r.u16()
                val entries = ArrayList<BlockEntry>(count)
                for (i in 0 until count) {
                    val idx = r.u32()
                    val codec = r.u8()
                    val len = r.u32()
                    if (len < 0 || len > 1024 * 1024) throw ProtocolException("block too large: $len")
                    entries.add(BlockEntry(idx, codec, r.bytes(len)))
                }
                Incoming.Frame(VideoFrame(seq, flags, baseSeq, blockSize, blocksX, blocksY, entries))
            }
            MsgType.WINDOW_LIST -> {
                val count = r.u8()
                if (count > WindowTopic.MAX_COUNT) throw ProtocolException("窗口列表过长: " + count)
                val list = ArrayList<WindowInfo>(count)
                for (i in 0 until count) {
                    val id = r.u32().toLong() and 0xffffffffL
                    val x = r.i32()
                    val y = r.i32()
                    val w = r.u32()
                    val h = r.u32()
                    val flags = r.u8()
                    val titleLen = r.u16()
                    if (titleLen > WindowTopic.MAX_TITLE_BYTES) {
                        throw ProtocolException("窗口标题过长: " + titleLen)
                    }
                    val title = String(r.bytes(titleLen), Charsets.UTF_8)
                    list.add(WindowInfo(id, x, y, w, h, flags, title))
                }
                Incoming.Windows(list)
            }
            MsgType.CAPTURE_RECT -> {
                val rect = CaptureRectInfo(
                    originX = r.i32(),
                    originY = r.i32(),
                    width = r.u32(),
                    height = r.u32(),
                    reason = r.u8(),
                )
                Incoming.CaptureRect(rect)
            }
            MsgType.VIDEO_AU -> Incoming.Au(
                VideoAu(
                    tsMs = r.u32(),
                    seq = r.u32(),
                    codec = r.u8(),
                    flags = r.u8(),
                    data = r.bytes(r.u32()),
                ),
            )
            MsgType.CURSOR_POS -> Incoming.CursorPos(r.i16(), r.i16(), r.bool())
            MsgType.CURSOR_SHAPE -> {
                val w = r.u16()
                val h = r.u16()
                r.i16(); r.i16()
                r.bytes(r.u32())
                Incoming.CursorShape(w, h)
            }
            MsgType.PING -> Incoming.Ping(r.u64())
            MsgType.PONG -> Incoming.Pong(r.u64())
            MsgType.SESSION_ENDED -> Incoming.SessionEnded
            else -> Incoming.Unknown(type)
        }
    }

    fun clientHello(clientId: ByteArray, nonceC: ByteArray): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.CLIENT_HELLO)
        w.u16(1)
        w.bytes(clientId)
        w.bytes(nonceC)
        return w.toByteArray()
    }

    /** SESSION_HELLO：ClientHello 字段 + 路由字节（账号会话模式）。 */
    fun sessionHello(clientId: ByteArray, nonceC: ByteArray, route: Int): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.SESSION_HELLO)
        w.u16(1)
        w.bytes(clientId)
        w.bytes(nonceC)
        w.u8(route)
        return w.toByteArray()
    }

    /** SERVER_HELLO 的编码形式，仅用于会话证词转录（与对端逐字节一致）。 */
    fun serverHello(hello: ServerHello): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.SERVER_HELLO)
        w.u16(hello.version)
        w.u32(hello.width)
        w.u32(hello.height)
        w.u16(hello.rotation)
        w.bytes(hello.nonceS)
        return w.toByteArray()
    }

    fun authRequest(mac: ByteArray): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.AUTH_REQUEST)
        w.bytes(mac)
        return w.toByteArray()
    }

    fun requestFull(): ByteArray = byteArrayOf(MsgType.REQUEST_FULL.toByte())

    fun videoAck(seq: Int, recvBytes: Long): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.VIDEO_ACK)
        w.u32(seq)
        w.u64(recvBytes)
        return w.toByteArray()
    }

    fun pong(tsMs: Long): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.PONG)
        w.u64(tsMs)
        return w.toByteArray()
    }

    fun selectDisplay(index: Int): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.SELECT_DISPLAY)
        w.u8(index)
        return w.toByteArray()
    }

    /**
     * SELECT_WINDOW(id)：0 = 整桌面，0xFFFFFFFF = 刷新列表（规范 §5.3）。
     * Kotlin 用 Long 承载 u32，编码取低 32 位。
     */
    fun selectWindow(id: Long): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.SELECT_WINDOW)
        w.u32(id.toInt())
        return w.toByteArray()
    }

    /** FRAME_RATE(fps)：目标帧率提示，对端可忽略（规范 §5.5）。 */
    fun frameRate(fps: Int): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.FRAME_RATE)
        w.u16(fps.coerceIn(1, 120))
        return w.toByteArray()
    }

    fun input(event: InputEvent): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.INPUT_EVENT)
        event.encode(w)
        return w.toByteArray()
    }
}

/** 主控端 → 被控端输入事件（crates/lrc-proto/src/input.rs）。 */
sealed class InputEvent {
    abstract fun encode(w: ByteWriter)

    class MouseMove(val x: Int, val y: Int) : InputEvent() {
        override fun encode(w: ByteWriter) {
            w.u8(0)
            w.i32(x)
            w.i32(y)
        }
    }

    class MouseButton(val button: Int, val down: Boolean, val x: Int, val y: Int) : InputEvent() {
        override fun encode(w: ByteWriter) {
            w.u8(1)
            w.u8(button)
            w.bool(down)
            w.i32(x)
            w.i32(y)
        }
    }

    class Wheel(val dx: Int, val dy: Int, val x: Int, val y: Int) : InputEvent() {
        override fun encode(w: ByteWriter) {
            w.u8(2)
            w.i16(dx)
            w.i16(dy)
            w.i32(x)
            w.i32(y)
        }
    }
}
