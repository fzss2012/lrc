package com.example.lrcdesktop.p3c9f2a17.content

import android.util.Log
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import kotlinx.coroutines.awaitCancellation
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import com.example.lrcdesktop.p3c9f2a17.net.AccountPrefs
import com.example.lrcdesktop.p3c9f2a17.platform.WindowShape
import com.example.lrcdesktop.p3c9f2a17.net.Caps
import com.example.lrcdesktop.p3c9f2a17.net.CaptureRectInfo
import com.example.lrcdesktop.p3c9f2a17.net.ConnectionGrant
import com.example.lrcdesktop.p3c9f2a17.net.Device
import com.example.lrcdesktop.p3c9f2a17.net.DeviceCatalog
import com.example.lrcdesktop.p3c9f2a17.net.DeviceStatus
import com.example.lrcdesktop.p3c9f2a17.net.DirectoryClient
import com.example.lrcdesktop.p3c9f2a17.net.DirectoryException
import com.example.lrcdesktop.p3c9f2a17.net.DirectoryReport
import com.example.lrcdesktop.p3c9f2a17.net.DisplayInfo
import com.example.lrcdesktop.p3c9f2a17.net.Endpoint
import com.example.lrcdesktop.p3c9f2a17.net.InputEvent
import com.example.lrcdesktop.p3c9f2a17.net.LinkStats
import com.example.lrcdesktop.p3c9f2a17.net.LrcSession
import com.example.lrcdesktop.p3c9f2a17.net.Path
import com.example.lrcdesktop.p3c9f2a17.net.ScreenBuffer
import com.example.lrcdesktop.p3c9f2a17.net.ServerHello
import com.example.lrcdesktop.p3c9f2a17.net.WindowInfo
import com.example.lrcdesktop.p3c9f2a17.net.WindowTopic
import com.pico.spatial.ui.design.Button
import com.pico.spatial.ui.design.Text
import com.pico.spatial.ui.design.TextField
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private fun fitRect(canvasW: Float, canvasH: Float, imgW: Int, imgH: Int, zoomed: Boolean): Rect {
    if (imgW <= 0 || imgH <= 0 || canvasW <= 0f || canvasH <= 0f) return Rect(0f, 0f, 0f, 0f)
    val scale = minOf(canvasW / imgW, canvasH / imgH) * (if (zoomed) 1.3f else 1f)
    val w = imgW * scale
    val h = imgH * scale
    val left = (canvasW - w) / 2f
    val top = (canvasH - h) / 2f
    return Rect(left, top, left + w, top + h)
}

private const val WINDOW_PAGE_SIZE = 6
private const val DEVICE_PAGE_SIZE = 5
private const val HEARTBEAT_MS = 10_000L

/**
 * 面板与连接流程，对齐 Windows 版本（docs/SPEC-PERSONAL-REMOTE.md）：
 * 账号登录 → 设备目录 → 点选设备 → 目录下发授权 → P2P 直连 → 会话专用密钥握手。
 *
 * 不再有「密码 + 信令地址 + 房间号」的手动入口：目标、房间和密钥全部来自目录授权。
 */
@Composable
fun HomePage() {
    val screen = remember { ScreenBuffer() }

    var status by remember { mutableStateOf("未连接") }
    var notice by remember { mutableStateOf("") }
    var connecting by remember { mutableStateOf(false) }
    var connected by remember { mutableStateOf(false) }
    var currentPath by remember { mutableStateOf<Path?>(null) }
    var frameTick by remember { mutableIntStateOf(0) }
    var displays by remember { mutableStateOf<List<DisplayInfo>>(emptyList()) }

    // ---- 账号与设备目录 ----
    val context = LocalContext.current
    val accountPrefs = remember { AccountPrefs(context) }
    val directory = remember { DirectoryClient() }
    val scope = rememberCoroutineScope()
    val deviceId = remember { accountPrefs.deviceId() }
    var myName by remember { mutableStateOf(accountPrefs.name()) }
    var account by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var token by remember { mutableStateOf<String?>(null) }
    var loggingIn by remember { mutableStateOf(false) }
    var loginError by remember { mutableStateOf("") }
    var devices by remember { mutableStateOf<List<Device>>(emptyList()) }
    var sessions by remember { mutableStateOf<List<com.example.lrcdesktop.p3c9f2a17.net.DirectorySession>>(emptyList()) }
    var snapshotAt by remember { mutableLongStateOf(0L) }
    var staleSince by remember { mutableStateOf("") }
    var devicePage by remember { mutableIntStateOf(0) }
    var targetDevice by remember { mutableStateOf<Device?>(null) }
    var grant by remember { mutableStateOf<ConnectionGrant?>(null) }
    // 剪贴板同步：本机变化推给对端；对端推来的写进本机（避免回声，记下最后一份远端文本）
    var clipboardNotice by remember { mutableStateOf("") }
    var lastRemoteClip by remember { mutableStateOf("") }
    var panelNotice by remember { mutableStateOf("") }
    var hostCaps by remember { mutableStateOf<Caps?>(null) }
    var syncClipboard by remember { mutableStateOf(false) }
    var zoomed by remember { mutableStateOf(false) }
    var switching by remember { mutableStateOf(false) }

    // ---- 窗口模式（窗口模式规范 §7.3） ----
    var windows by remember { mutableStateOf<List<WindowInfo>>(emptyList()) }
    var windowModeAvailable by remember { mutableStateOf<Boolean?>(null) }
    var selectedWindow by remember { mutableStateOf<WindowInfo?>(null) }
    var viewport by remember { mutableStateOf<CaptureRectInfo?>(null) }
    var showPicker by remember { mutableStateOf(false) }
    var windowPage by remember { mutableIntStateOf(0) }
    var minimized by remember { mutableStateOf(false) }
    // 调试用：--es lrc.connect <device_id>，拿到设备快照后自动连接该设备（免点击联调）
    var autoConnectId by remember { mutableStateOf<String?>(null) }
    var forceMinimized by remember { mutableStateOf(false) }
    var forcePicker by remember { mutableStateOf(false) }
    var autoWindowId by remember { mutableStateOf<Long?>(null) }

    // ---- 性能（60 fps 预算） ----
    var fps by remember { mutableIntStateOf(0) }
    var targetFps by remember { mutableIntStateOf(30) }
    var frameCount by remember { mutableIntStateOf(0) }
    var fpsWindowStart by remember { mutableLongStateOf(0L) }
    var lowFpsSeconds by remember { mutableIntStateOf(0) }
    var stats by remember { mutableStateOf<LinkStats?>(null) }

    val sessionRef = remember { arrayOfNulls<LrcSession>(1) }
    val launchIntent = remember {
        val debug = context.applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0
        (context as? android.app.Activity)?.intent?.takeIf { debug }
    }
    // 调试用：--es lrc.text <文本>，连上后自动发一次 KeyUnicode（真机验证文本注入）
    val debugText = remember { launchIntent?.getStringExtra("lrc.text") }
    var debugTextSent by remember { mutableStateOf(false) }
    // 调试用：--es lrc.clipsend <文本>，连上后把这段文本当作本机剪贴板推给对端（验证剪贴板回路）
    val debugClip = remember { launchIntent?.getStringExtra("lrc.clipsend") }
    var debugClipSent by remember { mutableStateOf(false) }

    LaunchedEffect(connected) {
        val text = debugText
        if (connected && text != null && !debugTextSent) {
            debugTextSent = true
            sessionRef[0]?.sendText(text)
            Log.i("lrc", "调试文本已发送 " + text.length + " 字")
            notice = "调试文本已发送 " + text.length + " 字"
        }
    }

    LaunchedEffect(connected, hostCaps) {
        val text = debugClip
        if (connected && syncClipboard && hostCaps != null && text != null && !debugClipSent) {
            debugClipSent = true
            sessionRef[0]?.sendClipboard(text)
            Log.i("lrc", "调试剪贴板已发送 " + text.length + " 字")
        }
    }

    fun resetWindowState() {
        hostCaps = null
        syncClipboard = false
        lastRemoteClip = ""
        zoomed = false
        switching = false
        windows = emptyList()
        windowModeAvailable = null
        selectedWindow = null
        viewport = null
        showPicker = false
        windowPage = 0
        minimized = false
    }

    fun disconnect(reason: String? = null) {
        sessionRef[0]?.stop()
        sessionRef[0] = null
        connected = false
        connecting = false
        resetWindowState()
        stats = null
        currentPath = null
        if (reason != null) status = reason
    }

    fun switchWindow(w: WindowInfo?) {
        if (!switching && w?.id == selectedWindow?.id) {
            showPicker = false
            return
        }
        switching = true
        zoomed = false
        selectedWindow = w
        minimized = false
        showPicker = false
        windowPage = 0
        notice = ""
        sessionRef[0]?.selectWindow(w?.id ?: WindowTopic.DESKTOP)
        targetFps = if (w != null) 60 else 30
        lowFpsSeconds = 0
        sessionRef[0]?.requestFrameRate(targetFps)
    }

    /** 目录不可用时不要把列表清空，只标记"未更新"。 */
    fun onDirectoryError(e: DirectoryException) {
        if (e.kind == DirectoryException.Kind.UNAUTHORIZED) {
            // 只清内存里的 token；账号名保留，下次打开只需输密码
            token = null
            accountPrefs.clear()
            loginError = "登录已过期，请重新输入密码"
            staleSince = ""
            return
        }
        staleSince = DeviceCatalog.localTime(System.currentTimeMillis() / 1000)
        Log.w("lrc", "设备目录暂不可用: " + (e.message ?: ""))
    }

    fun login() {
        if (loggingIn) return
        val acc = account.trim()
        if (acc.isEmpty() || password.isEmpty()) {
            loginError = "请输入账号和密码"
            return
        }
        loggingIn = true
        loginError = ""
        accountPrefs.rememberAccount(acc)
        Log.i("lrc", "开始登录 account=" + acc + " device=" + deviceId + " name=" + myName)
        status = "正在登录…"
        scope.launch {
            try {
                val result = withContext(Dispatchers.IO) {
                    directory.login(acc, password, deviceId, myName)
                }
                Log.i("lrc", "登录成功 room=" + result.room)
                accountPrefs.save(result.token, acc, myName)
                token = result.token
                password = ""
                status = "已登录 " + acc
            } catch (e: DirectoryException) {
                Log.w("lrc", "登录失败", e)
                loginError = when (e.kind) {
                    DirectoryException.Kind.UNAUTHORIZED -> "账号或密码错误"
                    DirectoryException.Kind.UNAVAILABLE -> {
                        val base = e.message ?: "暂时无法连接账号服务"
                        val cause = e.cause?.javaClass?.simpleName
                        if (cause != null && !base.contains(cause)) base + "（" + cause + "）" else base
                    }
                    else -> e.message ?: "登录被拒绝"
                }
            } finally {
                loggingIn = false
            }
        }
    }

    fun logout() {
        val t = token ?: return
        disconnect("已退出")
        targetDevice = null
        grant = null
        devices = emptyList()
        token = null
        accountPrefs.clear()
        scope.launch {
            runCatching { withContext(Dispatchers.IO) { directory.logout(t) } }
            withContext(Dispatchers.IO) { runCatching { directory.offline(t) } }
        }
    }

    /**
     * 主控端释放本次授权。
     *
     * 目录里 `disconnected` 只有被控端能调用；主控端结束/取消/失败一律用 `end`，
     * 否则目标设备会被这条会话锁住一个 WINDOW（30 秒），表现为"设备使用中"。
     */
    fun releaseSession(sessionId: String) {
        val t = token ?: return
        scope.launch {
            runCatching { withContext(Dispatchers.IO) { directory.end(t, sessionId) } }
        }
    }

    fun startSession(g: ConnectionGrant) {
        lateinit var session: LrcSession
        val listener = object : LrcSession.Listener {
            override fun onStatus(text: String) {
                if (sessionRef[0] !== session) return
                status = text
            }

            override fun onConnected(hello: ServerHello, path: Path) {
                if (sessionRef[0] !== session) return
                // 面板跟随远端比例：手机竖屏（595x1280）→ 竖屏面板；桌面 1920x1080 → 横屏
                if (hello.width > 0 && hello.height > 0) {
                    WindowShape.aspect.floatValue = hello.width.toFloat() / hello.height.toFloat()
                }
                screen.resize(hello.width, hello.height)
                connected = true
                connecting = false
                currentPath = path
                status = "已连接 " + hello.width + "x" + hello.height + " · " + path.wireName
                frameCount = 0
                fpsWindowStart = System.currentTimeMillis()
                // 不上报 directory.active：目录的 active/disconnected 由被控端在鉴权成功后上报，
                // 控制端调用会被服务端以 403「无权操作此会话」拒绝（见 scripts/deploy/directory.py）。
            }

            override fun onCapabilities(caps: Caps) {
                if (sessionRef[0] !== session) return
                // 注意：Kotlin 接口默认实现（jvm-default 未开启）在匿名对象上不会生成桥方法，
                // 不显式 override 会在收到 HostCaps 时抛 AbstractMethodError（真机踩坑）。
                hostCaps = caps
                Log.i("lrc", "能力协商: " + caps.toString())
                if (caps.viewOnly) {
                    status = "对端声明仅观看/协助（输入已禁用）"
                }
            }

            override fun onDisplays(list: List<DisplayInfo>) {
                if (sessionRef[0] !== session) return
                displays = list
            }

            override fun onWindows(list: List<WindowInfo>) {
                if (sessionRef[0] !== session) return
                windows = list
                if (windowPage * WINDOW_PAGE_SIZE >= list.size && windowPage > 0) windowPage = 0
                val auto = autoWindowId
                if (auto != null) {
                    val found = list.firstOrNull { it.id == auto }
                    if (found != null) {
                        autoWindowId = null
                        switchWindow(found)
                    }
                    if (forcePicker) showPicker = true
                }
                val cur = selectedWindow
                if (cur != null) {
                    val updated = list.firstOrNull { it.id == cur.id }
                    if (updated == null) {
                        switching = true
                        selectedWindow = null
                        minimized = false
                    } else {
                        selectedWindow = updated
                        minimized = updated.isMinimized
                    }
                }
            }

            override fun onWindowModeAvailable(available: Boolean) {
                if (sessionRef[0] !== session) return
                windowModeAvailable = available
                if (!available && showPicker) showPicker = false
            }

            override fun onViewportChanged(rect: CaptureRectInfo) {
                if (sessionRef[0] !== session) return
                if (rect.reason == CaptureRectInfo.REASON_DESKTOP ||
                    (rect.reason == CaptureRectInfo.REASON_SWITCH && selectedWindow != null)
                ) switching = false
                viewport = rect
                if (rect.reason == CaptureRectInfo.REASON_DESKTOP || rect.reason == CaptureRectInfo.REASON_OTHER) {
                    selectedWindow = null
                    minimized = false
                }
                notice = "视口 " + rect.width + "x" + rect.height + " · " + rect.reasonText()
            }

            override fun onWindowSelectTimeout() {
                if (sessionRef[0] !== session) return
                notice = "窗口切换未确认，请重新选择窗口或返回桌面"
            }

            override fun onFrameReady() {
                if (sessionRef[0] !== session) return
                frameTick++
                frameCount++
                val now = System.currentTimeMillis()
                if (fpsWindowStart == 0L) fpsWindowStart = now
                if (now - fpsWindowStart >= 1000L) {
                    val measured = frameCount
                    frameCount = 0
                    fpsWindowStart = now
                    fps = measured
                    if (targetFps > 30 && measured > 0 && measured < targetFps * 0.9) {
                        lowFpsSeconds++
                        if (lowFpsSeconds >= 2) {
                            targetFps = if (targetFps >= 60) 45 else 30
                            lowFpsSeconds = 0
                            sessionRef[0]?.requestFrameRate(targetFps)
                            notice = "帧率不足，降至 " + targetFps + " fps"
                        }
                    } else {
                        lowFpsSeconds = 0
                    }
                }
            }

            override fun onDisconnected(reason: String) {
                releaseSession(g.id)
                if (sessionRef[0] !== session) return
                sessionRef[0] = null
                val wasActive = connected || connecting
                connected = false
                connecting = false
                resetWindowState()
                stats = null
                currentPath = null
                targetDevice = null
                grant = null
                if (wasActive) status = "断开：" + reason
            }

            override fun onClipboard(text: String) {
                if (sessionRef[0] !== session || !syncClipboard) return
                lastRemoteClip = text
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                cm?.setPrimaryClip(ClipData.newPlainText("lrc", text))
                clipboardNotice = "已接收剪贴板 " + text.length + " 字"
                Log.i("lrc", "收到远端剪贴板 " + text.length + " 字")
            }
        }
        session = LrcSession(
            // 房间号在目录里是 u32，信令线格式也是 u32：按位截断成 Int 不会改变线上字节
            endpoint = Endpoint(signal = g.signal, room = g.room.toInt()),
            password = "",
            screen = screen,
            listener = listener,
            initialFrameRate = targetFps,
            secret = g.secret,
            clientIdHex = g.id,
            syncClipboard = syncClipboard,
        )
        sessionRef[0] = session
        session.start()
    }

    fun connectTo(device: Device) {
        val t = token ?: return
        if (connecting || connected) return
        targetDevice = device
        connecting = true
        panelNotice = ""
        status = "正在分配 " + DeviceCatalog.displayName(device.id, device.name, devices) + " …"
        scope.launch {
            try {
                val allocated = withContext(Dispatchers.IO) { directory.allocate(t, device.id) }
                grant = allocated
                startSession(allocated)
            } catch (e: DirectoryException) {
                // 目标被"使用中"挡住时，先收掉本机遗留的会话再重试一次：
                // 上一次连接若因进程被强制结束而没来得及 end，会话会一直挂着（active 无 deadline）。
                val stale = sessions.firstOrNull { it.controllerId == deviceId }
                if (stale != null && e.message?.contains("使用中") == true) {
                    Log.i("lrc", "回收本机遗留会话 " + stale.id)
                    runCatching { withContext(Dispatchers.IO) { directory.end(t, stale.id) } }
                    try {
                        val retry = withContext(Dispatchers.IO) { directory.allocate(t, device.id) }
                        grant = retry
                        startSession(retry)
                        return@launch
                    } catch (_: DirectoryException) {
                    }
                }
                connecting = false
                targetDevice = null
                grant = null
                val name = DeviceCatalog.displayName(device.id, device.name, devices)
                status = "暂时连不上 " + name + (e.message?.let { "：" + it } ?: "")
                onDirectoryError(e)
            }
        }
    }

    fun cancelConnect() {
        grant?.id?.let { releaseSession(it) }
        sessionRef[0]?.stop()
        sessionRef[0] = null
        connecting = false
        connected = false
        targetDevice = null
        grant = null
        status = "已取消"
    }

    // 心跳：10 秒一次，目录不可用时保留旧列表并标记更新时间（规格 §3）
    LaunchedEffect(token) {
        val t = token ?: return@LaunchedEffect
        while (true) {
            try {
                val snapshot = withContext(Dispatchers.IO) {
                    directory.heartbeat(t, DirectoryReport(allow = false, ready = true))
                }
                devices = snapshot.devices
                sessions = snapshot.sessions
                snapshotAt = snapshot.updatedAt
                staleSince = ""
                Log.i("lrc", "目录快照: " + snapshot.devices.size + " 台设备 · 更新于 " + snapshot.updatedAt)
                val auto = autoConnectId
                if (auto != null && !connecting && !connected) {
                    val found = snapshot.devices.firstOrNull { it.id == auto }
                    if (found != null) {
                        autoConnectId = null
                        Log.i("lrc", "自动连接 " + found.name)
                        connectTo(found)
                    }
                }
            } catch (e: DirectoryException) {
                onDirectoryError(e)
                if (e.kind == DirectoryException.Kind.UNAUTHORIZED) break
            }
            delay(HEARTBEAT_MS)
        }
    }

    // 恢复登录态；调试用 intent extras（窗口/覆盖层）仍然保留
    LaunchedEffect(Unit) {
        // 账号名总是预填（token 失效时用户只需补密码）
        accountPrefs.savedAccount().takeIf { it.isNotBlank() }?.let { account = it }
        myName = accountPrefs.name()
        accountPrefs.load()?.let { saved ->
            if (saved.account.isNotBlank()) account = saved.account
            token = saved.token
        }
        val intent = launchIntent ?: return@LaunchedEffect
        intent.getStringExtra("lrc.connect")?.takeIf { it.isNotBlank() }?.let { autoConnectId = it }
        intent.getStringExtra("lrc.window")?.toLongOrNull()?.let { autoWindowId = it }
        if (intent.getBooleanExtra("lrc.minimize", false)) forceMinimized = true
        if (intent.getBooleanExtra("lrc.picker", false)) forcePicker = true
    }

    // 链路统计每秒刷新一次
    LaunchedEffect(connected) {
        while (connected) {
            delay(1000)
            stats = sessionRef[0]?.stats()
            currentPath = sessionRef[0]?.path() ?: currentPath
        }
    }

    // 本机剪贴板变化 → 推给对端（与刚收到的远端文本相同的跳过，避免回声）
    LaunchedEffect(connected, syncClipboard) {
        if (!connected || !syncClipboard) return@LaunchedEffect
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            ?: return@LaunchedEffect
        val listener = object : ClipboardManager.OnPrimaryClipChangedListener {
            override fun onPrimaryClipChanged() {
                val text = cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)
                    ?.coerceToText(context)?.toString().orEmpty()
                if (text.isEmpty() || text == lastRemoteClip) return
                sessionRef[0]?.sendClipboard(text)
                clipboardNotice = "已发送剪贴板 " + text.length + " 字"
                Log.i("lrc", "推送本机剪贴板 " + text.length + " 字")
            }
        }
        cm.addPrimaryClipChangedListener(listener)
        try {
            awaitCancellation()
        } finally {
            cm.removePrimaryClipChangedListener(listener)
        }
    }

    if (!connected) {
        Column(
            modifier = Modifier.fillMaxSize().padding(28.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text("lrc 远程桌面")
            val t = token
            if (t == null) {
                Text("登录后，这台头显会加入「我的电脑」；在另一台电脑登录同一账号即可互相连接。")
                Text("账号")
                TextField(
                    value = account,
                    onValueChange = { account = it },
                    modifier = Modifier.fillMaxWidth(),
                )
                Text("密码")
                TextField(
                    value = password,
                    onValueChange = { password = it },
                    modifier = Modifier.fillMaxWidth(),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Button(onClick = { login() }) {
                        Text(if (loggingIn) "登录中…" else "登录")
                    }
                }
                if (loginError.isNotEmpty()) Text(loginError)
                Text("账号服务 " + DirectoryClient.DEFAULT_ENDPOINT)
            } else {
                Text("本机")
                Text(myName + "    " + deviceId.takeLast(6) + "    只作控制端")
                Text("我的其他电脑")
                val others = devices.filter { it.id != deviceId }
                if (others.isEmpty()) {
                    Text("在另一台电脑登录同一账号，它就会出现在这里")
                } else {
                    val pageCount = maxOf(1, (others.size + DEVICE_PAGE_SIZE - 1) / DEVICE_PAGE_SIZE)
                    if (devicePage >= pageCount) devicePage = pageCount - 1
                    val start = devicePage * DEVICE_PAGE_SIZE
                    for (i in start until minOf(start + DEVICE_PAGE_SIZE, others.size)) {
                        val d = others[i]
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            Text(DeviceCatalog.row(d, devices))
                            if (d.status == DeviceStatus.AVAILABLE && !connecting) {
                                Button(onClick = { connectTo(d) }) {
                                    Text("连接")
                                }
                            }
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        Button(onClick = { if (devicePage > 0) devicePage-- }) {
                            Text("上一页 " + (devicePage + 1) + "/" + pageCount)
                        }
                        Button(onClick = { if (devicePage + 1 < pageCount) devicePage++ }) {
                            Text("下一页")
                        }
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Button(onClick = { syncClipboard = !syncClipboard }, enabled = !connecting) {
                        Text(if (syncClipboard) "双向剪贴板 · 开" else "双向剪贴板 · 关")
                    }
                    Button(onClick = { logout() }) {
                        Text("退出登录")
                    }
                }
                if (staleSince.isNotEmpty()) {
                    Text("设备列表未更新 · " + DeviceCatalog.localTime(snapshotAt) + "（" + staleSince + " 尝试刷新失败）")
                }
                Text("账号 " + account)
            }
            if (panelNotice.isNotEmpty()) Text(panelNotice)
            Text(status)
            if (displays.isNotEmpty()) Text("显示输出 " + displays.size + " 个")
        }

        // 连接中：始终显示目标设备名，可取消（规格 §2）
        val target = targetDevice
        if (target != null) {
            Box(Modifier.fillMaxSize().drawBehind { drawRect(Color(0xD0000000.toInt())) }) {
                Column(
                    modifier = Modifier.align(Alignment.Center),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("正在连接 " + DeviceCatalog.displayName(target.id, target.name, devices))
                    Text(status)
                    Button(onClick = { cancelConnect() }) {
                        Text("取消")
                    }
                }
            }
        }
        return
    }

    val interactive = !switching && !minimized && !forceMinimized && !showPicker && !forcePicker
    Box(Modifier.fillMaxSize()) {
        Box(
            Modifier
                .fillMaxSize()
                .drawBehind {
                    val bmp = screen.bitmap() ?: return@drawBehind
                    if (frameTick < 0) return@drawBehind
                    val r = fitRect(size.width, size.height, bmp.width, bmp.height, zoomed)
                    if (r.width <= 0f || r.height <= 0f) return@drawBehind
                    drawRect(Color.Black)
                    drawImage(
                        bmp.asImageBitmap(),
                        dstOffset = IntOffset(r.left.toInt(), r.top.toInt()),
                        dstSize = IntSize(r.width.toInt(), r.height.toInt()),
                    )
                }
                .pointerInput(zoomed, interactive) {
                    if (!interactive) return@pointerInput
                    val session = sessionRef[0] ?: return@pointerInput
                    var held: InputEvent.MouseButton? = null
                    try {
                        awaitPointerEventScope {
                            while (true) {
                                val event = awaitPointerEvent()
                                val change = event.changes.firstOrNull() ?: continue
                                val iw = screen.width
                                val ih = screen.height
                                if (iw <= 0 || ih <= 0) continue
                                val r = fitRect(size.width.toFloat(), size.height.toFloat(), iw, ih, zoomed)
                                if (r.width <= 0f) continue
                                if (!r.contains(change.position) && held == null) continue
                                val px = ((change.position.x - r.left) / r.width * iw).toInt().coerceIn(0, iw - 1)
                                val py = ((change.position.y - r.top) / r.height * ih).toInt().coerceIn(0, ih - 1)
                                when (event.type) {
                                    PointerEventType.Press -> if (held == null) {
                                        session.sendInput(InputEvent.MouseMove(px, py))
                                        session.sendInput(InputEvent.MouseButton(0, true, px, py))
                                        held = InputEvent.MouseButton(0, false, px, py)
                                    }
                                    PointerEventType.Move -> session.sendInput(InputEvent.MouseMove(px, py))
                                    PointerEventType.Release -> if (held != null) {
                                        session.sendInput(InputEvent.MouseButton(0, false, px, py))
                                        held = null
                                    }
                                    else -> Unit
                                }
                                change.consume()
                            }
                        }
                    } finally {
                        held?.let { session.sendInput(it) }
                    }
                },
        )

        Row(
            modifier = Modifier.align(Alignment.TopStart).padding(12.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Button(onClick = { disconnect("已断开") }) {
                Text("断开")
            }
            if (windowModeAvailable == true) {
                if (selectedWindow != null || switching) {
                    Button(onClick = { switchWindow(null) }) {
                        Text("返回桌面")
                    }
                }
                Button(onClick = { showPicker = !showPicker }) {
                    Text("窗口 " + windows.size)
                }
            }
        }

        Column(
            modifier = Modifier.align(Alignment.TopEnd).padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            val win = selectedWindow
            val dims = if (win != null) win.width.toString() + "x" + win.height
            else viewport?.let { it.width.toString() + "x" + it.height } ?: "-"
            Text((if (win != null) "窗口：" + win.title else "桌面") + "  " + dims)
            val st = stats
            val rtt = if (st != null) " · rtt " + String.format("%.0f", st.rttMs) + "ms" else ""
            Text(fps.toString() + " fps · path=" + (currentPath?.wireName ?: "-") + rtt)
            if (notice.isNotEmpty()) Text(notice)
            if (windowModeAvailable == false) Text("对端不支持窗口模式")
        }

        val active = sessionRef[0]
        if (hostCaps?.viewOnly == true) {
            Text("仅观看 · 输入已禁用", modifier = Modifier.align(Alignment.BottomCenter))
        } else if (active != null) {
            androidx.compose.runtime.key(active) {
                DictationPanel(
                    modifier = Modifier.align(Alignment.BottomCenter).padding(12.dp),
                    session = active,
                    caps = hostCaps,
                    window = selectedWindow,
                    windows = windows,
                    available = interactive,
                    zoomed = zoomed,
                    onZoom = { zoomed = it },
                    onSwitch = { switchWindow(it) },
                    syncClipboard = syncClipboard,
                )
            }
        }

        if (showPicker || forcePicker) {
            Box(Modifier.fillMaxSize().drawBehind { drawRect(Color(0xF0000000.toInt())) }) {
                Column(
                    modifier = Modifier.align(Alignment.Center).padding(24.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text("选择窗口（" + windows.size + " 个，超出的用分页）")
                    if (windows.isEmpty()) {
                        Text("无可用窗口")
                    }
                    val pageCount = maxOf(1, (windows.size + WINDOW_PAGE_SIZE - 1) / WINDOW_PAGE_SIZE)
                    val start = windowPage * WINDOW_PAGE_SIZE
                    for (i in start until minOf(start + WINDOW_PAGE_SIZE, windows.size)) {
                        val w = windows[i]
                        Button(
                            onClick = { switchWindow(w) },
                            enabled = w.selectable,
                        ) {
                            val extra = if (w.isMinimized) "（最小化）" else if (w.isCrossDisplay) "（跨显示器）" else ""
                            Text(w.title.take(48) + "  " + w.width + "x" + w.height + extra)
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        Button(onClick = { if (windowPage > 0) windowPage-- }) {
                            Text("上一页 " + (windowPage + 1) + "/" + pageCount)
                        }
                        Button(onClick = { if (windowPage + 1 < pageCount) windowPage++ }) {
                            Text("下一页")
                        }
                        Button(onClick = { sessionRef[0]?.refreshWindows() }) {
                            Text("刷新")
                        }
                        Button(onClick = {
                            showPicker = false
                            forcePicker = false
                        }) {
                            Text("关闭")
                        }
                    }
                }
            }
        }

        if (minimized || forceMinimized) {
            Box(Modifier.fillMaxSize().drawBehind { drawRect(Color(0xF0000000.toInt())) }) {
                Column(
                    modifier = Modifier.align(Alignment.Center),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("窗口已最小化")
                    Text("对端已暂停发送画面")
                    Button(onClick = { switchWindow(null) }) {
                        Text("返回桌面")
                    }
                }
            }
        }
    }
}
