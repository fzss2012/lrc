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

    /** 客户端能力声明（鉴权成功后发一次，CAPABILITIES.md §1）。 */
    const val CLIENT_CAPS = 0x08

    /** 被控端能力回应（只在收到 CLIENT_CAPS 后回）。 */
    const val HOST_CAPS = 0x09
    const val VIDEO_FRAME = 0x10
    const val CURSOR_SHAPE = 0x11
    const val CURSOR_POS = 0x12
    const val VIDEO_ACK = 0x13
    const val VIDEO_AU = 0x14
    const val AUDIO_FRAME = 0x15
    const val INPUT_EVENT = 0x20
    const val TEXT_COMMIT = 0x21
    const val TEXT_RESULT = 0x22
    const val REQUEST_FULL = 0x30
    const val SELECT_DISPLAY = 0x31
    const val DISPLAY_LIST = 0x32
    const val WINDOW_LIST = 0x33
    const val SELECT_WINDOW = 0x34
    const val CAPTURE_RECT = 0x35
    const val FRAME_RATE = 0x36
    /** 剪贴板文本（双向，CLIPBOARD 能力位门控）。 */
    const val CLIPBOARD = 0x37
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

/** CLIENT_CAPS / HOST_CAPS 的 feature bits（对应 lrc-proto 的 feature_bits）。 */
object FeatureBits {
    const val WINDOW_MODE = 1
    const val MULTI_DISPLAY = 1 shl 1
    const val AUDIO_OPUS = 1 shl 2
    const val VIDEO_H264 = 1 shl 3
    const val VIDEO_HEVC = 1 shl 4
    const val KEYBOARD = 1 shl 5
    const val IME = 1 shl 6
    const val CLIPBOARD = 1 shl 7
    const val FRAME_RATE_HINT = 1 shl 8

    /** 被控端只投屏/协助（只有 HostCaps 有意义）。 */
    const val VIEW_ONLY = 1 shl 9
    const val TEXT_COMMIT = 1 shl 10
}

object TextStatus {
    const val OK = 0
    const val FOCUS_CHANGED = 1
    const val UNAVAILABLE = 2
    const val INVALID = 3
    const val UNCERTAIN = 4
}

/** CAPS.codec_mask 的位定义（注意不是 CodecTag 的编号，是能力位）。 */
object CodecBits {
    const val LOSSLESS = 1
    const val JPEG = 1 shl 1
    const val RAW = 1 shl 2
    const val H264 = 1 shl 3
    const val HEVC = 1 shl 4

    /** 块模式三项全开（永远可用的兜底）。 */
    const val BLOCKS = LOSSLESS or JPEG or RAW
}

/** CAPS.audio_mask 的位定义。 */
object AudioBits {
    const val OPUS = 1
}

/** 能力声明（CLIENT_CAPS 0x08 / HOST_CAPS 0x09，固定 10 字节）。 */
class Caps(
    val features: Int,
    val maxFps: Int,
    val maxBlockSize: Int,
    val codecMask: Int,
    val audioMask: Int,
) {
    fun supports(feature: Int): Boolean = features and feature != 0

    val windowMode: Boolean get() = supports(FeatureBits.WINDOW_MODE)
    val viewOnly: Boolean get() = supports(FeatureBits.VIEW_ONLY)

    val audioOpus: Boolean
        get() = supports(FeatureBits.AUDIO_OPUS) && (audioMask and AudioBits.OPUS) != 0

    /** 视频编码能力位：H.264 优先（CAPABILITIES.md §5）。0 = 不支持。 */
    val preferredVideoCodec: Int
        get() = when {
            supports(FeatureBits.VIDEO_H264) && (codecMask and CodecBits.H264) != 0 -> CodecBits.H264
            supports(FeatureBits.VIDEO_HEVC) && (codecMask and CodecBits.HEVC) != 0 -> CodecBits.HEVC
            else -> 0
        }

    override fun toString(): String =
        "Caps(features=0x" + Integer.toHexString(features) + ", maxFps=" + maxFps +
            ", maxBlockSize=" + maxBlockSize + ", codecMask=0x" + Integer.toHexString(codecMask) +
            ", audioMask=0x" + Integer.toHexString(audioMask) + ")"

    companion object {
        /**
         * PICO 主控端能力：窗口 + 多屏 + 帧率提示 + H.264 视频；块模式兜底。
         *
         * 视频通道用于桌面模式（窗口模式 v1 仍是块模式，host 选窗后会强制回块）。
         * 只声明 H.264，被控端会自动选 h264_nvenc（HEVC 解码留到后续）。
         */
        fun mobileController(maxFps: Int = 60, maxBlockSize: Int = 64, clipboard: Boolean = false): Caps = Caps(
            features = FeatureBits.WINDOW_MODE or
                FeatureBits.MULTI_DISPLAY or
                FeatureBits.KEYBOARD or
                FeatureBits.IME or
                FeatureBits.TEXT_COMMIT or
                (if (clipboard) FeatureBits.CLIPBOARD else 0) or
                FeatureBits.FRAME_RATE_HINT or
                FeatureBits.VIDEO_H264,
            maxFps = maxFps,
            maxBlockSize = maxBlockSize,
            codecMask = CodecBits.BLOCKS or CodecBits.H264,
            // 音频代码保留（OpusAudioPlayer），但 PICO 6.3 的 MediaCodec Opus 解码器不出 PCM，
            // 先不声明 AUDIO_OPUS（待 NDK libopus 再打开）。见 AGENTS「音频卡点」。
            audioMask = 0,
        )

        /** 老端（不发 caps）的默认值，仅用于测试/日志说明。 */
        fun legacyPeer(): Caps = Caps(
            features = FeatureBits.MULTI_DISPLAY or FeatureBits.KEYBOARD or FeatureBits.IME,
            maxFps = 0,
            maxBlockSize = 0,
            codecMask = CodecBits.BLOCKS,
            audioMask = 0,
        )
    }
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

/** M3 音频帧（0x15）：默认 Opus 48k/2ch/20ms。 */
class AudioFrame(
    val tsMs: Int,
    val seq: Int,
    val flags: Int,
    val sampleRate: Int,
    val channels: Int,
    val data: ByteArray,
) {
    val isOpus: Boolean get() = (flags and 1) != 0
    val isPcmS16: Boolean get() = (flags and 2) != 0
}

sealed class Incoming {
    class Hello(val hello: ServerHello) : Incoming()
    /** 被控端证明（0x06）：账号会话模式下先于 AuthRequest 下发。 */
    class Proof(val tag: ByteArray) : Incoming()
    class Auth(val ok: Boolean, val reason: Int) : Incoming()
    class Displays(val list: List<DisplayInfo>) : Incoming()

    /** 被控端能力回应（HOST_CAPS）：只有发过 ClientCaps 才会收到。 */
    class HostCaps(val caps: Caps) : Incoming()
    data class TextResult(val requestId: Long, val status: Int) : Incoming()

    /** 剪贴板（CLIPBOARD）：kind=SET 时 text 有效，要求写进本机剪贴板。 */
    class Clipboard(val kind: Int, val text: String) : Incoming()

    /** 窗口列表（WINDOW_LIST）：收到即证明对端支持窗口模式。 */
    class Windows(val list: List<WindowInfo>) : Incoming()

    /** 帧空间变更（CAPTURE_RECT）：客户端必须按新尺寸重建 [ScreenBuffer] 视口。 */
    class CaptureRect(val rect: CaptureRectInfo) : Incoming()
    class Frame(val frame: VideoFrame) : Incoming()
    class Au(val au: VideoAu) : Incoming()
    class Audio(val frame: AudioFrame) : Incoming()
    class CursorPos(val x: Int, val y: Int, val visible: Boolean) : Incoming()
    class CursorShape(val width: Int, val height: Int) : Incoming()
    class Ping(val tsMs: Long) : Incoming()
    class Pong(val tsMs: Long) : Incoming()
    object SessionEnded : Incoming()
    class Unknown(val type: Int) : Incoming()
}

object Proto {
    const val MAX_TEXT_BYTES = 16 * 1024
    /** 与 lrc-proto 的 MAX_CLIPBOARD 对齐：单次剪贴板文本上限（UTF-8 字节）。 */
    const val MAX_CLIPBOARD_BYTES = 256 * 1024

    /** CLIPBOARD 的 kind 取值（与 crates/lrc-proto 的 clipboard_kind 一致）。 */
    const val CLIPBOARD_SET = 0
    const val CLIPBOARD_REQUEST = 1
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
            MsgType.HOST_CAPS -> Incoming.HostCaps(readCaps(r))
            MsgType.TEXT_RESULT -> {
                val id = r.u32().toLong() and 0xffffffffL
                val status = r.u8()
                if (r.remaining() != 0 || status !in TextStatus.OK..TextStatus.UNCERTAIN) {
                    throw ProtocolException("非法文本回执")
                }
                Incoming.TextResult(id, status)
            }
            MsgType.CLIPBOARD -> {
                val kind = r.u8()
                val len = r.u32()
                if (len < 0 || len > MAX_CLIPBOARD_BYTES) throw ProtocolException("clipboard 过长")
                Incoming.Clipboard(kind, String(r.bytes(len), Charsets.UTF_8))
            }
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
                    val title = decodeStrictUtf8(r.bytes(titleLen))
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
            MsgType.AUDIO_FRAME -> Incoming.Audio(
                AudioFrame(
                    tsMs = r.u32(),
                    seq = r.u32(),
                    flags = r.u8(),
                    sampleRate = r.u16(),
                    channels = r.u8(),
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

    /**
     * 严格 UTF-8 解码：非法字节序列抛 ProtocolException（与 Rust 侧一致）。
     *
     * 不能用 String(bytes, UTF_8)：Java 会用替换字符静默吃掉非法序列，三端行为就漂移了。
     */
    private fun decodeStrictUtf8(bytes: ByteArray): String {
        val decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(java.nio.charset.CodingErrorAction.REPORT)
            .onUnmappableCharacter(java.nio.charset.CodingErrorAction.REPORT)
        return try {
            decoder.decode(java.nio.ByteBuffer.wrap(bytes)).toString()
        } catch (e: java.nio.charset.CharacterCodingException) {
            throw ProtocolException("窗口标题不是合法 UTF-8: " + e.message)
        }
    }

    /** 读 10 字节固定 caps 载荷（CAPABILITIES.md §1）。 */
    private fun readCaps(r: ByteReader): Caps = Caps(
        features = r.u32(),
        maxFps = r.u16(),
        maxBlockSize = r.u16(),
        codecMask = r.u8(),
        audioMask = r.u8(),
    )

    private fun writeCaps(w: ByteWriter, caps: Caps) {
        w.u32(caps.features)
        w.u16(caps.maxFps)
        w.u16(caps.maxBlockSize)
        w.u8(caps.codecMask)
        w.u8(caps.audioMask)
    }

    /** PICO 主控端能力。整段输入无需打开双向剪贴板同步。 */
    fun mobileControllerCaps(maxFps: Int = 60, clipboard: Boolean = false): Caps =
        Caps.mobileController(maxFps, clipboard = clipboard)

    /** CLIENT_CAPS(0x08)：客户端能力声明（鉴权成功后发一次）。 */
    fun clientCaps(caps: Caps): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.CLIENT_CAPS)
        writeCaps(w, caps)
        return w.toByteArray()
    }

    /** HOST_CAPS(0x09) 的编码形式（测试伪造对端用）。 */
    fun hostCaps(caps: Caps): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.HOST_CAPS)
        writeCaps(w, caps)
        return w.toByteArray()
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

    fun validText(text: String, windowId: Long, submit: Boolean): Boolean =
        windowId in 0L until WindowTopic.REFRESH && text.isNotEmpty() &&
            text.length <= MAX_TEXT_BYTES && text.toByteArray().size <= MAX_TEXT_BYTES &&
            text.none { (it < ' ' && it != '\n' && it != '\t') || it == '\u007f' } &&
            (!submit || (windowId != WindowTopic.DESKTOP && '\n' !in text && '\t' !in text))

    fun textCommit(requestId: Long, windowId: Long, submit: Boolean, text: String): ByteArray {
        require(requestId in 1L..0xffffffffL && validText(text, windowId, submit))
        val data = text.toByteArray()
        return ByteWriter().apply {
            u8(MsgType.TEXT_COMMIT)
            u32(requestId.toInt())
            u32(windowId.toInt())
            bool(submit)
            u32(data.size)
            bytes(data)
        }.toByteArray()
    }

    /** CLIPBOARD(kind=SET, text)：把本机剪贴板推给对端。 */
    fun clipboardText(text: String): ByteArray {
        val bytes = text.toByteArray(Charsets.UTF_8)
        val trimmed = if (bytes.size > MAX_CLIPBOARD_BYTES) {
            // 截断到上限且不切坏多字节字符
            var cut = MAX_CLIPBOARD_BYTES
            while (cut > 0 && (bytes[cut - 1].toInt() and 0xC0) == 0x80) cut--
            bytes.copyOfRange(0, cut)
        } else {
            bytes
        }
        val w = ByteWriter()
        w.u8(MsgType.CLIPBOARD)
        w.u8(CLIPBOARD_SET)
        w.u32(trimmed.size)
        w.bytes(trimmed)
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

    /**
     * 文本输入（语音听写 / 输入法提交的字符）：kind=4，u32 码点小端 + bool down。
     * 对齐 crates/lrc-proto/src/input.rs 的 KeyUnicode；被控端按码点注入。
     */
    class KeyUnicode(val codepoint: Int, val down: Boolean) : InputEvent() {
        override fun encode(w: ByteWriter) {
            w.u8(4)
            w.u32(codepoint)
            w.bool(down)
        }
    }
}
