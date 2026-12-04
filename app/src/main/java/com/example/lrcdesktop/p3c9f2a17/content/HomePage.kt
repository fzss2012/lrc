package com.example.lrcdesktop.p3c9f2a17.content

import android.util.Log
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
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
import com.example.lrcdesktop.p3c9f2a17.net.CaptureRectInfo
import com.example.lrcdesktop.p3c9f2a17.net.DisplayInfo
import com.example.lrcdesktop.p3c9f2a17.net.Endpoint
import com.example.lrcdesktop.p3c9f2a17.net.InputEvent
import com.example.lrcdesktop.p3c9f2a17.net.LinkStats
import com.example.lrcdesktop.p3c9f2a17.net.LrcSession
import com.example.lrcdesktop.p3c9f2a17.net.Path
import com.example.lrcdesktop.p3c9f2a17.net.PathPolicy
import com.example.lrcdesktop.p3c9f2a17.net.PrefsPathMemory
import com.example.lrcdesktop.p3c9f2a17.net.ScreenBuffer
import com.example.lrcdesktop.p3c9f2a17.net.ServerHello
import com.example.lrcdesktop.p3c9f2a17.net.WindowInfo
import com.example.lrcdesktop.p3c9f2a17.net.WindowTopic
import com.pico.spatial.ui.design.Button
import com.pico.spatial.ui.design.Text
import com.pico.spatial.ui.design.TextField
import kotlinx.coroutines.delay

private fun fitRect(canvasW: Float, canvasH: Float, imgW: Int, imgH: Int): Rect {
    if (imgW <= 0 || imgH <= 0 || canvasW <= 0f || canvasH <= 0f) return Rect(0f, 0f, 0f, 0f)
    val scale = minOf(canvasW / imgW, canvasH / imgH)
    val w = imgW * scale
    val h = imgH * scale
    val left = (canvasW - w) / 2f
    val top = (canvasH - h) / 2f
    return Rect(left, top, left + w, top + h)
}

private const val WINDOW_PAGE_SIZE = 6

@Composable
fun HomePage() {
    val screen = remember { ScreenBuffer() }
    var address by remember { mutableStateOf("10.0.2.2:17802") }
    var password by remember { mutableStateOf("1234") }
    var signal by remember { mutableStateOf("") }
    var room by remember { mutableStateOf("1") }
    var policy by remember { mutableStateOf(PathPolicy.AUTO) }
    var preferLocalProbe by remember { mutableStateOf(true) }

    var status by remember { mutableStateOf("未连接") }
    var notice by remember { mutableStateOf("") }
    var connecting by remember { mutableStateOf(false) }
    var connected by remember { mutableStateOf(false) }
    var currentPath by remember { mutableStateOf<Path?>(null) }
    var frameTick by remember { mutableIntStateOf(0) }
    var displays by remember { mutableStateOf<List<DisplayInfo>>(emptyList()) }

    // ---- 窗口模式（窗口模式规范 §7.3） ----
    var windows by remember { mutableStateOf<List<WindowInfo>>(emptyList()) }
    var windowModeAvailable by remember { mutableStateOf<Boolean?>(null) }
    var selectedWindow by remember { mutableStateOf<WindowInfo?>(null) }
    var viewport by remember { mutableStateOf<CaptureRectInfo?>(null) }
    var showPicker by remember { mutableStateOf(false) }
    var windowPage by remember { mutableIntStateOf(0) }
    var minimized by remember { mutableStateOf(false) }
    // 调试用：连上并收到窗口列表后自动切到这个窗口 id（免点击联调）
    var autoWindowId by remember { mutableStateOf<Long?>(null) }
    // 调试用：强制显示覆盖层，便于模拟器截图验证（--ez lrc.minimize true / --ez lrc.picker true）
    var forceMinimized by remember { mutableStateOf(false) }
    var forcePicker by remember { mutableStateOf(false) }

    // ---- 性能（60 fps 预算） ----
    var fps by remember { mutableIntStateOf(0) }
    // 桌面模式目标 30 fps（现状），切到窗口模式后提到 60 fps（窗口模式规范 §3）
    var targetFps by remember { mutableIntStateOf(30) }
    var frameCount by remember { mutableIntStateOf(0) }
    var fpsWindowStart by remember { mutableLongStateOf(0L) }
    var lowFpsSeconds by remember { mutableIntStateOf(0) }
    var stats by remember { mutableStateOf<LinkStats?>(null) }

    val sessionRef = remember { arrayOfNulls<LrcSession>(1) }
    val context = LocalContext.current
    val launchIntent = remember { (context as? android.app.Activity)?.intent }

    fun resetWindowState() {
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
        selectedWindow = w
        minimized = false
        showPicker = false
        windowPage = 0
        notice = ""
        sessionRef[0]?.selectWindow(w?.id ?: WindowTopic.DESKTOP)
        // 窗口模式目标 60 fps，回桌面按现状 30 fps（规范 §3 / §6.3）
        targetFps = if (w != null) 60 else 30
        lowFpsSeconds = 0
        sessionRef[0]?.requestFrameRate(targetFps)
    }

    fun connect() {
        if (connecting || connected) return
        val text = address.trim()
        val idx = text.lastIndexOf(':')
        val host = if (idx > 0) text.substring(0, idx) else text
        val port = if (idx > 0) text.substring(idx + 1).toIntOrNull() ?: 7800 else 7800
        if (host.isBlank()) {
            status = "请输入被控端地址"
            return
        }
        connecting = true
        notice = ""
        status = "连接 " + host + ":" + port + " …"
        val endpoint = Endpoint(
            host = host,
            port = port,
            signal = signal.trim().ifEmpty { null },
            room = room.trim().toIntOrNull() ?: 1,
            policy = policy,
            preferLocalTcpProbe = preferLocalProbe,
        )
        val listener = object : LrcSession.Listener {
            override fun onStatus(text: String) {
                status = text
            }

            override fun onConnected(hello: ServerHello, path: Path) {
                screen.resize(hello.width, hello.height)
                connected = true
                connecting = false
                currentPath = path
                status = "已连接 " + hello.width + "x" + hello.height + " · " + path.wireName
                frameCount = 0
                fpsWindowStart = System.currentTimeMillis()
            }

            override fun onDisplays(list: List<DisplayInfo>) {
                displays = list
            }

            override fun onWindows(list: List<WindowInfo>) {
                windows = list
                if (windowPage * WINDOW_PAGE_SIZE >= list.size && windowPage > 0) windowPage = 0
                val auto = autoWindowId
                if (auto != null) {
                    val target = list.firstOrNull { it.id == auto }
                    if (target != null) {
                        autoWindowId = null
                        switchWindow(target)
                    }
                    if (forcePicker) showPicker = true
                }
                val cur = selectedWindow
                if (cur != null) {
                    val updated = list.firstOrNull { it.id == cur.id }
                    if (updated == null) {
                        // 窗口被关闭：对端会发 WINDOW_LIST + CAPTURE_RECT（回桌面）
                        selectedWindow = null
                        minimized = false
                    } else {
                        selectedWindow = updated
                        minimized = updated.isMinimized
                    }
                }
            }

            override fun onWindowModeAvailable(available: Boolean) {
                windowModeAvailable = available
                if (!available && showPicker) showPicker = false
            }

            override fun onViewportChanged(rect: CaptureRectInfo) {
                viewport = rect
                if (rect.reason == CaptureRectInfo.REASON_DESKTOP || rect.reason == CaptureRectInfo.REASON_OTHER) {
                    selectedWindow = null
                    minimized = false
                }
                notice = "视口 " + rect.width + "x" + rect.height + " · " + rect.reasonText()
            }

            override fun onWindowSelectTimeout() {
                notice = "对端未响应窗口切换（3 秒无 CAPTURE_RECT）"
            }

            override fun onFrameReady() {
                frameTick++
                frameCount++
                val now = System.currentTimeMillis()
                if (fpsWindowStart == 0L) fpsWindowStart = now
                if (now - fpsWindowStart >= 1000L) {
                    val measured = frameCount
                    frameCount = 0
                    fpsWindowStart = now
                    fps = measured
                    // 自适应降级（规范 §6.3）：连续 2 秒掉帧 > 10% 时 60 → 45 → 30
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
                if (connected || connecting) {
                    connected = false
                    connecting = false
                    resetWindowState()
                    stats = null
                    currentPath = null
                    status = "断开：" + reason
                }
            }
        }
        val session = LrcSession(
            endpoint = endpoint,
            password = password,
            screen = screen,
            listener = listener,
            pathMemory = PrefsPathMemory(context.applicationContext),
            initialFrameRate = targetFps,
        )
        sessionRef[0] = session
        session.start()
    }

    // 链路统计每秒刷新一次（rtt / loss / inflight / amplification）
    LaunchedEffect(connected) {
        while (connected) {
            delay(1000)
            stats = sessionRef[0]?.stats()
            currentPath = sessionRef[0]?.path() ?: currentPath
        }
    }

    // 调试/自动化入口：
    // am start -n ... --es lrc.host 10.0.2.2:17802 --es lrc.password 1234 --ez lrc.auto true
    //   [--es lrc.signal 10.0.2.2:7801 --ei lrc.room 1234 --es lrc.path auto]
    LaunchedEffect(Unit) {
        val intent = launchIntent ?: return@LaunchedEffect
        intent.getStringExtra("lrc.host")?.takeIf { it.isNotBlank() }?.let { address = it }
        intent.getStringExtra("lrc.password")?.takeIf { it.isNotBlank() }?.let { password = it }
        intent.getStringExtra("lrc.signal")?.takeIf { it.isNotBlank() }?.let { signal = it }
        intent.getStringExtra("lrc.path")?.let { policy = PathPolicy.fromWire(it) }
        // lrc.room 既支持 --ei（int，规范 §10）也支持 --es（字符串）
        val roomInt = intent.getIntExtra("lrc.room", Int.MIN_VALUE)
        if (roomInt != Int.MIN_VALUE) room = roomInt.toString()
        else intent.getStringExtra("lrc.room")?.toIntOrNull()?.let { room = it.toString() }
        if (intent.hasExtra("lrc.probe")) preferLocalProbe = intent.getBooleanExtra("lrc.probe", true)
        intent.getStringExtra("lrc.window")?.toLongOrNull()?.let { autoWindowId = it }
        if (intent.getBooleanExtra("lrc.minimize", false)) forceMinimized = true
        if (intent.getBooleanExtra("lrc.picker", false)) forcePicker = true
        if (intent.getBooleanExtra("lrc.auto", false)) connect()
    }

    if (!connected) {
        Column(
            modifier = Modifier.fillMaxSize().padding(28.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text("lrc 远程桌面")
            Text("被控端地址（模拟器访问本机用 10.0.2.2）")
            TextField(
                value = address,
                onValueChange = { address = it },
                modifier = Modifier.fillMaxWidth(),
            )
            Text("连接密码")
            TextField(
                value = password,
                onValueChange = { password = it },
                modifier = Modifier.fillMaxWidth(),
            )
            Text("信令地址（留空 = 只用 TCP；例如 10.0.2.2:7801）")
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                TextField(
                    value = signal,
                    onValueChange = { signal = it },
                    modifier = Modifier.weight(0.72f),
                )
                TextField(
                    value = room,
                    onValueChange = { room = it.filter { c -> c.isDigit() } },
                    modifier = Modifier.weight(0.24f),
                )
            }
            Text("路径策略：direct_udp → relay_udp → tcp")
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for (p in listOf(PathPolicy.AUTO, PathPolicy.DIRECT, PathPolicy.RELAY, PathPolicy.TCP)) {
                    Button(onClick = { policy = p }) {
                        Text((if (policy == p) "● " else "") + p.wireName)
                    }
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Button(onClick = { connect() }) {
                    Text(if (connecting) "连接中…" else "连接")
                }
                Button(onClick = { preferLocalProbe = !preferLocalProbe }) {
                    Text("同网段探测：" + if (preferLocalProbe) "开" else "关")
                }
            }
            Text(status)
            if (displays.isNotEmpty()) {
                Text("显示输出 " + displays.size + " 个")
            }
        }
        return
    }

    Box(Modifier.fillMaxSize()) {
        // ---- 远程画面 ----
        Box(
            Modifier
                .fillMaxSize()
                .drawBehind {
                    val bmp = screen.bitmap() ?: return@drawBehind
                    if (frameTick < 0) return@drawBehind
                    val r = fitRect(size.width, size.height, bmp.width, bmp.height)
                    if (r.width <= 0f || r.height <= 0f) return@drawBehind
                    drawRect(Color.Black)
                    drawImage(
                        bmp.asImageBitmap(),
                        dstOffset = IntOffset(r.left.toInt(), r.top.toInt()),
                        dstSize = IntSize(r.width.toInt(), r.height.toInt()),
                    )
                }
                .pointerInput(Unit) {
                    awaitPointerEventScope {
                        while (true) {
                            val event = awaitPointerEvent()
                            val change = event.changes.firstOrNull() ?: continue
                            // 输入坐标一律是 viewport 局部坐标（窗口模式规范 §4.1），由对端加 origin
                            val iw = screen.width
                            val ih = screen.height
                            if (iw <= 0 || ih <= 0) continue
                            val r = fitRect(size.width.toFloat(), size.height.toFloat(), iw, ih)
                            if (r.width <= 0f) continue
                            val px = ((change.position.x - r.left) / r.width * iw).toInt().coerceIn(0, iw - 1)
                            val py = ((change.position.y - r.top) / r.height * ih).toInt().coerceIn(0, ih - 1)
                            val session = sessionRef[0]
                            Log.d("lrc", "pointer " + event.type + " at " + px + "," + py)
                            when (event.type) {
                                PointerEventType.Press -> {
                                    session?.sendInput(InputEvent.MouseMove(px, py))
                                    session?.sendInput(InputEvent.MouseButton(0, true, px, py))
                                }
                                PointerEventType.Move -> session?.sendInput(InputEvent.MouseMove(px, py))
                                PointerEventType.Release -> session?.sendInput(InputEvent.MouseButton(0, false, px, py))
                                else -> Unit
                            }
                            change.consume()
                        }
                    }
                },
        )

        // ---- 顶部工具栏 ----
        Row(
            modifier = Modifier.align(Alignment.TopStart).padding(12.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Button(onClick = { disconnect("已断开") }) {
                Text("断开")
            }
            // 只有对端确认支持窗口模式才出现入口（规范 W5：不支持时不可见）
            if (windowModeAvailable == true) {
                if (selectedWindow != null) {
                    Button(onClick = { switchWindow(null) }) {
                        Text("返回桌面")
                    }
                }
                Button(onClick = { showPicker = !showPicker }) {
                    Text("窗口 " + windows.size)
                }
            }
        }

        // ---- 状态栏：窗口标题/尺寸 · fps · path · rtt（规范 §7.3） ----
        Column(
            modifier = Modifier.align(Alignment.TopEnd).padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            val win = selectedWindow
            val dims = if (win != null) win.width.toString() + "×" + win.height
            else viewport?.let { it.width.toString() + "×" + it.height } ?: "-"
            Text((if (win != null) "窗口：" + win.title else "桌面") + "  " + dims)
            val st = stats
            val rtt = if (st != null) " · rtt " + String.format("%.0f", st.rttMs) + "ms" else ""
            Text(fps.toString() + " fps · path=" + (currentPath?.wireName ?: "-") + rtt)
            if (notice.isNotEmpty()) Text(notice)
            if (windowModeAvailable == false) Text("对端不支持窗口模式")
        }

        // ---- 窗口选择覆盖层 ----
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
                            Text(w.title.take(48) + "  " + w.width + "×" + w.height + extra)
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        Button(onClick = {
                            if (windowPage > 0) windowPage--
                        }) {
                            Text("上一页 " + (windowPage + 1) + "/" + pageCount)
                        }
                        Button(onClick = {
                            if (windowPage + 1 < pageCount) windowPage++
                        }) {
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

        // ---- 最小化覆盖层：不显示过期画面（规范 §7.3 / §9） ----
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
