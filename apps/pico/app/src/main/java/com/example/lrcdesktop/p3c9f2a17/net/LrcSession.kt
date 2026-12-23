package com.example.lrcdesktop.p3c9f2a17.net

import android.os.Handler
import android.os.Looper
import android.util.Log
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull
import java.io.EOFException
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicBoolean
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * 会话回调的投递目标。生产实现是 Android 主线程 Handler；单元测试注入同步实现，
 * 这样伪造对端的端到端测试不需要 Looper（窗口模式规范 §10.2）。
 */
interface SessionDispatcher {
    fun post(runnable: Runnable)
    fun postDelayed(delayMs: Long, runnable: Runnable)
    fun remove(runnable: Runnable)
}

/** 生产实现：Android 主线程。 */
class AndroidMainDispatcher : SessionDispatcher {
    private val handler = Handler(Looper.getMainLooper())
    override fun post(runnable: Runnable) {
        handler.post(runnable)
    }

    override fun postDelayed(delayMs: Long, runnable: Runnable) {
        handler.postDelayed(runnable, delayMs)
    }

    override fun remove(runnable: Runnable) {
        handler.removeCallbacks(runnable)
    }
}

/**
 * 主控端会话：建链（P2P 打洞）→ HMAC 握手 → 收 VideoFrame 解码到 [ScreenBuffer]。
 *
 * 线程模型：一个工作线程负责建链/握手/收流；UI 线程只做 Bitmap 同步与绘制。
 * 传输细节全部由 [Link] 抽象，本类只认 P2P 直连（P2P 规范 §3.1）。
 *
 * 窗口模式（窗口模式规范 §7.2）：
 * - 收到 WINDOW_LIST 即认定对端支持窗口模式；1 秒内没收到则回调 onWindowModeAvailable(false)
 * - 收到 CAPTURE_RECT → [ScreenBuffer.setViewport] → 清脏区 → 发 REQUEST_FULL → 回调
 * - [selectWindow] 后 3 秒内没有 CAPTURE_RECT 回 onWindowSelectTimeout
 */
class LrcSession(
    private val endpoint: Endpoint,
    private val password: String,
    private val screen: ScreenBuffer,
    private val listener: Listener,
    private val initialFrameRate: Int = DEFAULT_FRAME_RATE,
    /** 账号会话模式下目录下发的会话专用密钥（64 位十六进制）；非空即走受管握手。 */
    private val secret: String? = null,
    /** 目录下发的会话 ID（32 位十六进制），受管握手时作为 client_id。 */
    private val clientIdHex: String? = null,
    /** 测试注入：跳过打洞，直接使用给定链路；生产为 null。 */
    private val linkFactory: (() -> Link)? = null,
    private val dispatcher: SessionDispatcher = AndroidMainDispatcher(),
    private val syncClipboard: Boolean = false,
) {
    interface Listener {
        fun onStatus(text: String)

        /** 握手完成；[path] 是本次实际使用的传输路径。 */
        fun onConnected(hello: ServerHello, path: Path)

    /**
     * 能力协商结果（HOST_CAPS，CAPABILITIES.md §3）。
     *
     * 默认空实现：老调用方不关心也能编译；UI 想显示"仅观看/协助"时覆盖它。
     */
    fun onCapabilities(caps: Caps) {}

        fun onDisplays(list: List<DisplayInfo>)

        /** 窗口列表下发（窗口模式规范 §5.2）。 */
        fun onWindows(list: List<WindowInfo>)

        /** 能力探测结果：false = 对端不支持窗口模式，UI 隐藏入口。 */
        fun onWindowModeAvailable(available: Boolean)

        /** 帧空间变更（CAPTURE_RECT），UI 需要更新状态栏。 */
        fun onViewportChanged(rect: CaptureRectInfo)

        /** SELECT_WINDOW 后 3 秒没有收到 CAPTURE_RECT。 */
        fun onWindowSelectTimeout()

        fun onFrameReady()

        fun onDisconnected(reason: String)

        /** 对端推来了剪贴板文本（CLIPBOARD_SET）。 */
        fun onClipboard(text: String) {}
    }

    private val main = dispatcher
    private var dirty = DirtyRegion()
    private val dirtyLock = Any()
    private val flushPending = AtomicBoolean(false)
    private val random = SecureRandom()

    @Volatile
    private var running = true

    @Volatile
    private var link: Link? = null

    @Volatile
    private var receivedBytes = 0L

    @Volatile
    private var currentPath: Path? = null

    @Volatile
    private var windowModeSeen = false

    /** 被控端能力（老被控端不发 HostCaps 时保持 null = legacy）。 */
    @Volatile
    var hostCaps: Caps? = null
        private set

    /** 被控端声明 VIEW_ONLY：只观看/协助，本端不发任何输入事件。 */
    @Volatile
    private var hostViewOnly = false

    private data class PendingText(val id: Long, val result: CompletableDeferred<Int>)

    @Volatile
    private var pendingText: PendingText? = null
    private var lastTextId = 0L

    /** 等待 CAPTURE_RECT 的窗口 id；null = 没有待确认的切换请求。 */
    @Volatile
    private var pendingWindowSelect: Long? = null

    @Volatile
    private var pendingWindowSinceNs = 0L

    /** 对端桌面尺寸（ServerHello）；VideoAu 只在桌面模式使用。 */
    private var displayWidth = 0
    private var displayHeight = 0

    /** H.264 硬解；窗口模式期间为 null（host 在窗口模式强制块模式）。 */
    private var h264: H264Decoder? = null
    private var auCount = 0L

    /** Opus 音频（M3/Phase 1）；收到第一个 AudioFrame 时懒启动。 */
    private var audio: OpusAudioPlayer? = null

    private val windowCapabilityCheck = Runnable {
        if (running && !windowModeSeen) {
            Log.i("lrc", "1 秒内未收到 WINDOW_LIST，对端不支持窗口模式")
            listener.onWindowModeAvailable(false)
        }
    }

    fun start() {
        Thread({ runSession() }, "lrc-session").start()
    }

    fun stop() {
        running = false
        pendingText?.result?.complete(TextStatus.UNCERTAIN)
        main.remove(windowCapabilityCheck)
        h264?.close()
        h264 = null
        audio?.close()
        audio = null
        closeQuietly()
    }

    fun sendInput(event: InputEvent) {
        // VIEW_ONLY（Harmony 投屏/协助等）：隐藏键鼠入口等价于本地丢弃，不上传输入
        if (hostViewOnly) {
            Log.i("lrc", "对端声明 VIEW_ONLY，丢弃输入事件")
            return
        }
        send(Proto.input(event))
    }

    /**
     * 逐码点发送文本（KeyUnicode down+up），供串流页文本框/语音听写使用。
     * 代理对按一个码点发送，避免把 emoji 拆成两个无效字符。
     */
    fun sendText(text: String) {
        var i = 0
        while (i < text.length) {
            val cp = text.codePointAt(i)
            sendInput(InputEvent.KeyUnicode(cp, true))
            sendInput(InputEvent.KeyUnicode(cp, false))
            i += Character.charCount(cp)
        }
    }

    /** 主线程一次只提交一份草稿。超时后的迟到回执不能清空下一份草稿。 */
    suspend fun commitText(windowId: Long, text: String, submit: Boolean): Int {
        if (!Proto.validText(text, windowId, submit)) return TextStatus.INVALID
        val current = link ?: return TextStatus.UNAVAILABLE
        if (!running || hostViewOnly || hostCaps?.supports(FeatureBits.TEXT_COMMIT) != true ||
            pendingWindowSelect != null || pendingText != null || lastTextId == 0xffffffffL
        ) return TextStatus.UNAVAILABLE
        val request = PendingText(++lastTextId, CompletableDeferred())
        pendingText = request
        try {
            val payload = Proto.textCommit(request.id, windowId, submit, text)
            try {
                current.sendMessage(payload)
            } catch (_: Exception) {
                return TextStatus.UNCERTAIN
            }
            return withTimeoutOrNull(5_000L) { request.result.await() } ?: TextStatus.UNCERTAIN
        } finally {
            pendingText = null
        }
    }

    /** 把本机剪贴板推给对端（对端声明 CLIPBOARD 能力时才发）。 */
    fun sendClipboard(text: String) {
        val caps = hostCaps
        if (!syncClipboard || caps?.supports(FeatureBits.CLIPBOARD) != true) return
        if (hostViewOnly) return
        if (text.isEmpty()) return
        send(Proto.clipboardText(text))
    }

    fun selectDisplay(index: Int) = send(Proto.selectDisplay(index))

    /** 切换采集窗口；0 = 整桌面，0xFFFFFFFF = 刷新列表（窗口模式规范 §5.3）。 */
    fun selectWindow(id: Long) {
        if (link == null) return
        if (id != WindowTopic.REFRESH) {
            pendingWindowSinceNs = System.nanoTime()
            pendingWindowSelect = id
        }
        send(Proto.selectWindow(id))
    }

    /** 主动刷新窗口列表（等同于 SELECT_WINDOW(0xFFFFFFFF)）。 */
    fun refreshWindows() = selectWindow(WindowTopic.REFRESH)

    /** 目标帧率提示（规范 §5.5；对端可忽略）。 */
    fun requestFrameRate(fps: Int) = send(Proto.frameRate(fps))

    /** 链路质量；未连接返回 null。 */
    fun stats(): LinkStats? = try {
        link?.stats()
    } catch (_: Exception) {
        null
    }

    /** 当前传输路径；未连接时为 null。 */
    fun path(): Path? = currentPath

    private fun runSession() {
        var reason = "连接已关闭"
        try {
            status("P2P 打洞连接…")
            val l = linkFactory?.invoke() ?: PathSelector(endpoint).connect(
                { text -> status(text) },
                // 账号模式：被控端可能还没看到 pending session / 还没登记 relay，等最多 20s
                roomEmptyWaitMs = if (secret != null) 20_000 else 0,
            )
            link = l
            currentPath = l.path
            Log.i("lrc", "link established path=" + l.path.wireName)
            status("握手…")
            val hello = handshake(l)
            displayWidth = hello.width
            displayHeight = hello.height
            Log.i("lrc", "handshake ok, remote=" + hello.width + "x" + hello.height + ", path=" + l.path.wireName)
            status("已连接 " + hello.width + "x" + hello.height + " · " + l.path.wireName)
            main.post(Runnable { listener.onConnected(hello, l.path) })
            // 能力协商（CAPABILITIES.md §3）：鉴权成功后先声明本端能力。
            // Phase 1 起声明 H.264 视频（桌面模式硬解）；音频仍不声明。
            l.sendMessage(Proto.clientCaps(Proto.mobileControllerCaps(clipboard = syncClipboard)))
            l.sendMessage(Proto.requestFull())
            // 首帧率提示：桌面模式 60 会由对端 --fps 钳制，窗口模式下这是目标 60 fps
            l.sendMessage(Proto.frameRate(initialFrameRate))
            // 能力探测：鉴权成功后 1 秒内没发 WINDOW_LIST 就认定不支持（规范 §5.6）
            main.postDelayed(WINDOW_LIST_WAIT_MS, windowCapabilityCheck)
            readLoop(l)
            reason = "对端关闭了连接"
        } catch (e: AuthException) {
            reason = e.message ?: "认证失败"
        } catch (e: LinkDeadException) {
            reason = if (!running) "已断开" else (e.message ?: "链路断开")
        } catch (e: Exception) {
            reason = if (!running) "已断开" else (e.message ?: e.javaClass.simpleName)
            Log.w("lrc", "session ended: " + reason, e)
        } finally {
            running = false
            pendingText?.result?.complete(TextStatus.UNCERTAIN)
            main.remove(windowCapabilityCheck)
            closeQuietly()
            main.post(Runnable { listener.onDisconnected(reason) })
        }
    }

    private class AuthException(message: String) : Exception(message)

    private fun handshake(link: Link): ServerHello {
        val managed = secret != null
        val clientId = if (managed) {
            SessionAuth.parseId(clientIdHex.orEmpty())
                ?: throw AuthException("会话 ID 非法：" + clientIdHex)
        } else {
            ByteArray(16).also { random.nextBytes(it) }
        }
        val nonceC = ByteArray(16).also { random.nextBytes(it) }
        val route = SessionRoute.of(currentPath?.wireName ?: link.path.wireName)
        // 受管会话用 SESSION_HELLO 携带路由；旧模式仍是 CLIENT_HELLO
        val opening = if (managed) Proto.sessionHello(clientId, nonceC, route) else Proto.clientHello(clientId, nonceC)
        link.sendMessage(opening)
        val hello = when (val msg = Proto.parse(readOrThrow(link, "期望 ServerHello"))) {
            is Incoming.Hello -> msg.hello
            else -> throw AuthException("期望 ServerHello，收到其他消息")
        }
        if (hello.version != 1) throw AuthException("协议版本不匹配：对端 v" + hello.version)
        val mac = if (managed) {
            val serverBytes = Proto.serverHello(hello)
            val key = secret!!
            when (val msg = Proto.parse(readOrThrow(link, "期望 HostProof"))) {
                is Incoming.Proof -> if (!SessionAuth.verifyHost(key, opening, serverBytes, msg.tag)) {
                    throw AuthException("目标设备身份验证失败")
                }
                else -> throw AuthException("期望 HostProof，收到其他消息")
            }
            SessionAuth.controllerProof(key, opening, serverBytes)
        } else {
            hmac(password.toByteArray(Charsets.UTF_8), nonceC + hello.nonceS)
        }
        link.sendMessage(Proto.authRequest(mac))
        when (val msg = Proto.parse(readOrThrow(link, "期望 AuthResult"))) {
            is Incoming.Auth -> if (!msg.ok) throw AuthException("认证失败：" + AuthReason.text(msg.reason))
            else -> throw AuthException("期望 AuthResult，收到其他消息")
        }
        return hello
    }

    private fun readOrThrow(link: Link, what: String): ByteArray =
        link.readMessage(HANDSHAKE_TIMEOUT_MS) ?: throw AuthException(what + " 超时（" + HANDSHAKE_TIMEOUT_MS + "ms）")

    private fun readLoop(link: Link) {
        var lastSeq = 0
        while (running) {
            val payload = link.readMessage(READ_TICK_MS)
            checkWindowSelectTimeout()
            if (payload == null) {
                continue
            }
            receivedBytes += payload.size
            val msg = try {
                Proto.parse(payload)
            } catch (e: ProtocolException) {
                Log.w("lrc", "忽略非法消息: " + e.message)
                continue
            }
            when (msg) {
                is Incoming.Frame -> {
                    if (screen.width == 0) continue
                    val full = screen.applyFrame(msg.frame)
                    lastSeq = msg.frame.seq
                    markDirty(msg.frame, full)
                    send(Proto.videoAck(lastSeq, receivedBytes))
                }
                is Incoming.Windows -> {
                    val first = !windowModeSeen
                    windowModeSeen = true
                    if (first) main.remove(windowCapabilityCheck)
                    main.post(Runnable {
                        listener.onWindows(msg.list)
                        if (first) listener.onWindowModeAvailable(true)
                    })
                }
                is Incoming.TextResult -> {
                    pendingText?.takeIf { it.id == msg.requestId }?.result?.complete(msg.status)
                }
                is Incoming.Clipboard -> {
                    if (syncClipboard && hostCaps?.supports(FeatureBits.CLIPBOARD) == true && !hostViewOnly &&
                        msg.kind == Proto.CLIPBOARD_SET && msg.text.isNotEmpty()
                    ) {
                        val text = msg.text
                        main.post(Runnable { listener.onClipboard(text) })
                    }
                }
                is Incoming.Au -> {
                    // 视频通道只在桌面模式：窗口模式 host 强制块模式，不会发 AU。
                    if (screen.width == 0) continue
                    if (screen.width != displayWidth || screen.height != displayHeight) {
                        // 尺寸不符（窗口视口/切屏中）：丢弃这一帧，只回 ack 保证流控
                        lastSeq = msg.au.seq
                        send(Proto.videoAck(lastSeq, receivedBytes))
                        continue
                    }
                    lastSeq = msg.au.seq
                    auCount += 1
                    if (auCount % 30L == 0L) {
                        Log.i("lrc", "VideoAu 收到 " + auCount + " 帧，最近 " + msg.au.data.size + "B key=" + (msg.au.flags and 1))
                    }
                    val codec = h264 ?: H264Decoder(screen.width, screen.height) { pixels ->
                        if (screen.applyFullPixels(pixels)) {
                            main.post(Runnable { listener.onFrameReady() })
                        } else {
                            Log.w("lrc", "H.264 帧尺寸与视口不符，丢弃（" + screen.width + "x" + screen.height + "）")
                        }
                    }.also { h264 = it }
                    codec.feed(msg.au.data, msg.au.flags and 1 != 0)
                    send(Proto.videoAck(lastSeq, receivedBytes))
                }
                is Incoming.Audio -> {
                    val f = msg.frame
                    if (!f.isOpus || f.data.isEmpty()) continue
                    // Opus 解码器在 PICO 上只支持 48000（media_codecs_google_c2_audio.xml: ranges=48000）；
                    // AudioFrame.sample_rate 是采集端格式（可能是 44100），不能拿它配 MediaCodec。
                    val player = audio ?: OpusAudioPlayer(48_000, f.channels.coerceIn(1, 2))
                        .also { audio = it }
                    player.feed(f.data)
                }
                is Incoming.HostCaps -> onHostCaps(msg.caps)
                is Incoming.CaptureRect -> onCaptureRect(link, msg.rect)
                is Incoming.Displays -> main.post(Runnable { listener.onDisplays(msg.list) })
                is Incoming.Ping -> send(Proto.pong(msg.tsMs))
                is Incoming.SessionEnded -> throw EOFException("被控端结束了会话")
                else -> Unit
            }
        }
    }

    /** 处理 HOST_CAPS：记录能力 + VIEW_ONLY + 窗口入口可用性。 */
    private fun onHostCaps(caps: Caps) {
        hostCaps = caps
        hostViewOnly = caps.viewOnly
        Log.i("lrc", "能力协商：host=" + caps)
        main.post(Runnable { listener.onCapabilities(caps) })
        if (!caps.windowMode) {
            // 被控端明确说不支持窗口模式：不必再等 WINDOW_LIST 的 1 秒探测
            main.remove(windowCapabilityCheck)
            main.post(Runnable { listener.onWindowModeAvailable(false) })
        }
    }

    private fun onCaptureRect(link: Link, rect: CaptureRectInfo) {
        if (!rect.isValid) {
            // 规范 §9：非法 viewport（0 或 > 16384）忽略消息，保持当前视口并记录日志
            Log.w("lrc", "非法 CAPTURE_RECT " + rect.width + "x" + rect.height + "，保持当前视口")
            return
        }
        // 窗口模式 v1 只用块模式：选窗后关掉视频解码器（避免桌面尺寸的 AU 写进窗口视口）
        h264?.close()
        h264 = null
        val changed = screen.setViewport(rect.width, rect.height)
        synchronized(dirtyLock) { dirty.reset() }
        // W4 口径：从发出 SELECT_WINDOW 到 CAPTURE_RECT 生效（协议往返 + 视口重建）
        val switchMs = if (pendingWindowSinceNs > 0L) (System.nanoTime() - pendingWindowSinceNs) / 1_000_000L else -1L
        if (rect.reason == CaptureRectInfo.REASON_DESKTOP ||
            (rect.reason == CaptureRectInfo.REASON_SWITCH && pendingWindowSelect != WindowTopic.DESKTOP)
        ) {
            pendingWindowSelect = null
            pendingWindowSinceNs = 0L
        }
        // 规范 §5.4：应用视口后应当再发一次 REQUEST_FULL（幂等，兜底）
        link.sendMessage(Proto.requestFull())
        Log.i("lrc", "viewport " + rect.width + "x" + rect.height + " changed=" + changed + " reason=" + rect.reasonText() + " switchMs=" + switchMs)
        main.post(Runnable { listener.onViewportChanged(rect) })
    }

    private fun checkWindowSelectTimeout() {
        val id = pendingWindowSelect ?: return
        if (System.nanoTime() - pendingWindowSinceNs < WINDOW_SELECT_TIMEOUT_NS) return
        pendingWindowSelect = null
        Log.w("lrc", "SELECT_WINDOW(" + id + ") 3 秒内没有 CAPTURE_RECT")
        main.post(Runnable { listener.onWindowSelectTimeout() })
    }

    private fun markDirty(frame: VideoFrame, full: Boolean) {
        val w = screen.width
        val h = screen.height
        synchronized(dirtyLock) {
            if (full) {
                dirty.add(0, 0, w, h)
            } else {
                val bs = frame.blockSize
                val bx = frame.blocksX
                for (e in frame.entries) {
                    if (e.idx < 0 || e.idx >= frame.blockCount) continue
                    val x = (e.idx % bx) * bs
                    val y = (e.idx / bx) * bs
                    dirty.add(x, y, minOf(bs, w - x), minOf(bs, h - y))
                }
            }
        }
        if (flushPending.compareAndSet(false, true)) {
            main.post(Runnable {
                val region: DirtyRegion
                synchronized(dirtyLock) {
                    region = dirty
                    dirty = DirtyRegion()
                }
                flushPending.set(false)
                screen.flushToBitmap(region)
                listener.onFrameReady()
            })
        }
    }

    private fun send(payload: ByteArray) {
        val l = link ?: return
        try {
            l.sendMessage(payload)
        } catch (e: Exception) {
            Log.d("lrc", "发送失败: " + (e.message ?: ""))
        }
    }

    private fun status(text: String) = main.post(Runnable { listener.onStatus(text) })

    private fun closeQuietly() {
        val l = link
        link = null
        try {
            l?.close()
        } catch (_: Exception) {
        }
    }

    private fun hmac(key: ByteArray, data: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key, "HmacSHA256"))
        return mac.doFinal(data)
    }

    companion object {
        /** 窗口模式规范 §5.6：鉴权成功后 1 秒内未收到 WINDOW_LIST 视为不支持。 */
        const val WINDOW_LIST_WAIT_MS = 1000L

        /** 窗口模式规范 §5.6：SELECT_WINDOW 后 3 秒内未收到 CAPTURE_RECT 提示对端未响应。 */
        const val WINDOW_SELECT_TIMEOUT_NS = 3_000_000_000L

        private const val HANDSHAKE_TIMEOUT_MS = 8000
        private const val READ_TICK_MS = 250
        const val DEFAULT_FRAME_RATE = 60
    }
}
