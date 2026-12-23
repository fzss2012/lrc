package com.example.lrcdesktop.p3c9f2a17.content

import android.Manifest
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.PackageManager
import androidx.core.net.toUri
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import com.example.lrcdesktop.p3c9f2a17.net.*
import com.example.lrcdesktop.p3c9f2a17.platform.LaunchActivity
import com.example.lrcdesktop.p3c9f2a17.speech.PcVoiceConfig
import com.example.lrcdesktop.p3c9f2a17.speech.VoiceInput
import com.pico.spatial.ui.design.Button
import com.pico.spatial.ui.design.Text
import com.pico.spatial.ui.design.TextField
import kotlinx.coroutines.launch

private tailrec fun Context.activity(): ComponentActivity? = when (this) {
    is ComponentActivity -> this
    is ContextWrapper -> baseContext.activity()
    else -> null
}

private enum class Mic { IDLE, STARTING, LISTENING, STOPPING }

/** 状态只保存在当前远程会话。换窗、出现遮罩或应用退到后台时取消未完成的识别。 */
@Composable
internal fun DictationPanel(
    modifier: Modifier,
    session: LrcSession,
    caps: Caps?,
    window: WindowInfo?,
    windows: List<WindowInfo>,
    available: Boolean,
    zoomed: Boolean,
    onZoom: (Boolean) -> Unit,
    onSwitch: (WindowInfo?) -> Unit,
    syncClipboard: Boolean,
) {
    val context = LocalContext.current
    val activity = remember(context) { context.activity() }
    val scope = rememberCoroutineScope()
    val id = window?.id ?: WindowTopic.DESKTOP
    val drafts = remember { mutableMapOf<Long, MutableState<Draft>>() }
    val draftState = drafts.getOrPut(id) { mutableStateOf(Draft()) }
    var draft by draftState
    val activeDraft by rememberUpdatedState(draftState)
    val batch = caps?.supports(FeatureBits.TEXT_COMMIT) == true
    val focused = window == null || (window.isFocused && !window.isMinimized)
    // 部分 X11 窗口管理器不公布活动窗口，仍由新主机实时查输入焦点。
    val unknownFocus = window != null && windows.none { it.isFocused }
    val canType = available && (focused || (unknownFocus && batch)) && caps?.viewOnly != true
    var expanded by remember { mutableStateOf(false) }
    var settings by remember { mutableStateOf(false) }
    var pc by remember { mutableStateOf<PcVoiceConfig?>(null) }
    var shortcut by remember { mutableStateOf(false) }
    var sending by remember { mutableStateOf(false) }
    var confirmSubmit by remember(id, canType, draft.text, available) { mutableStateOf(false) }
    var mic by remember { mutableStateOf(Mic.IDLE) }
    var voice by remember { mutableStateOf<VoiceInput?>(null) }
    var preview by remember { mutableStateOf("") }
    var command by remember { mutableStateOf(false) }
    var held by remember { mutableStateOf(false) }
    var resumeDictation by remember { mutableStateOf(false) }
    val currentWindows by rememberUpdatedState(windows)
    val busy = sending || mic != Mic.IDLE

    fun cancelVoice() {
        voice?.close()
        voice = null
        held = false
        mic = Mic.IDLE
        preview = ""
        resumeDictation = false
    }

    val permission = remember(activity) {
        activity?.activityResultRegistry?.register("lrc.dictation", ActivityResultContracts.RequestPermission()) {
            // 授权返回时用户可能已松开手柄或切换窗口，不自动开麦。
            activeDraft.value = activeDraft.value.copy(message = if (it) "权限已开启，请再次点听写" else "未授权麦克风，可使用系统键盘听写")
        }
    }
    DisposableEffect(activity) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_PAUSE) cancelVoice()
        }
        activity?.lifecycle?.addObserver(observer)
        onDispose {
            activity?.lifecycle?.removeObserver(observer)
            permission?.unregister()
            cancelVoice()
        }
    }
    DisposableEffect(id, available) {
        onDispose { cancelVoice() }
    }

    fun start(asCommand: Boolean, hold: Boolean = false) {
        if (!available || sending || mic != Mic.IDLE || settings) return
        expanded = true
        confirmSubmit = false
        if (activity == null || permission == null) {
            draft = draft.copy(message = "无法打开麦克风，请点文本框用系统听写")
            return
        }
        if (!activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED) || !activity.hasWindowFocus()) {
            draft = draft.copy(message = "请先激活 PICO 远控窗口")
            return
        }
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            permission.launch(Manifest.permission.RECORD_AUDIO)
            return
        }
        command = asCommand
        held = hold
        mic = Mic.STARTING
        draft = draft.copy(message = "")
        val input = VoiceInput(
            activity,
            onPartial = { preview = it },
            onFinal = { text ->
                cancelVoice()
                if (!asCommand) {
                    draft = draft.append(text)
                } else {
                    when (val action = voiceCommand(text, currentWindows)) {
                        VoiceCommand.NewLine -> draft = draft.append("\n")
                        VoiceCommand.Clear -> draft = draft.replace("")
                        VoiceCommand.Undo -> draft = draft.undo()
                        VoiceCommand.Desktop -> if (window != null) onSwitch(null)
                        VoiceCommand.Continue -> resumeDictation = true
                        VoiceCommand.ZoomIn -> onZoom(true)
                        VoiceCommand.ZoomOut -> onZoom(false)
                        is VoiceCommand.Switch -> if (action.window.id != id) onSwitch(action.window)
                        is VoiceCommand.Error -> draft = draft.copy(message = action.reason)
                    }
                }
            },
            onError = {
                cancelVoice()
                draft = draft.copy(message = it)
            },
            pc = pc,
        )
        input.onReady = { mic = Mic.LISTENING }
        voice = input
        input.start()
    }

    fun stop() {
        if (mic == Mic.STARTING) cancelVoice()
        if (mic != Mic.LISTENING) return
        mic = Mic.STOPPING
        held = false
        voice?.stop()
    }

    LaunchedEffect(resumeDictation) {
        if (resumeDictation) {
            resumeDictation = false
            start(false)
        }
    }
    val handlePress by rememberUpdatedState<(Boolean?) -> Unit> { down ->
        when (down) {
            true -> start(false, hold = true)
            false -> if (held) stop()
            null -> if (held) cancelVoice()
        }
    }
    DisposableEffect(activity, shortcut, available, settings) {
        val owner = activity as? LaunchActivity
        if (shortcut && available && !settings) owner?.pushToTalk = { handlePress(it) }
        onDispose { owner?.pushToTalk = null }
    }

    fun send(submit: Boolean) {
        if (!canType || sending || mic != Mic.IDLE || draft.text.isEmpty()) return
        val snapshot = draft
        val text = snapshot.text.replace("\r\n", "\n")
        if (!Proto.validText(text, id, submit)) {
            draft = snapshot.copy(message = "请检查特殊字符和长度，单次最多 16 KiB")
            return
        }
        confirmSubmit = false
        if (!batch) {
            if (session.hostCaps?.supports(FeatureBits.TEXT_COMMIT) == true) {
                draft = snapshot.copy(message = "主机能力已更新，请再次确认")
                return
            }
            if (submit || '\n' in text || '\t' in text || session.hostCaps?.viewOnly == true) {
                draft = snapshot.copy(message = "旧主机只支持单行输入")
                return
            }
            session.sendText(text)
            draft = snapshot.copy(message = "旧主机无回执，已保留草稿，请核对远端")
            return
        }
        sending = true
        scope.launch {
            try {
                val status = session.commitText(id, text, submit)
                // 回执属于发起时的窗口，切换后不能清空新窗口的草稿。
                draft = snapshot.finish(status, submit)
            } finally {
                sending = false
            }
        }
    }

    if (!available) return
    val gap = Arrangement.spacedBy(8.dp)
    Column(
        modifier.pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } }
            .drawBehind { drawRoundRect(Color(0xED131C2B.toInt()), cornerRadius = androidx.compose.ui.geometry.CornerRadius(24f)) }
            .padding(12.dp),
        verticalArrangement = gap,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        if (settings) {
            VoiceSettings(pc, shortcut, syncClipboard,
                onShortcut = { shortcut = it },
                onConfig = { pc = it; settings = false }, onClose = { settings = false })
            return@Column
        }
        if (expanded) {
            val target = when {
                window == null -> "桌面 · 当前键盘焦点"
                focused -> "已聚焦 · " + window.title.take(32)
                unknownFocus && batch -> "填写前主机将核对焦点 · " + window.title.take(32)
                else -> "请先点远端输入框 · " + window.title.take(32)
            }
            val source = pc?.let { "录音发往 " + it.endpoint.toUri().host } ?: "头显听写"
            Text("$target    $source")
            TextField(
                value = if (mic != Mic.IDLE && !command) draft.text + preview else draft.text,
                onValueChange = { if (!busy) draft = draft.edit(it) },
                modifier = Modifier.fillMaxWidth(0.83f),
                readOnly = busy,
                singleLine = false,
                maxLines = 3,
                placeholder = { Text("说话后在这里校对，也可点此用系统键盘听写") },
            )
            val hint = when {
                sending -> "正在等待主机回执…"
                mic == Mic.STARTING -> "正在准备麦克风…"
                mic == Mic.STOPPING -> "正在识别…"
                mic == Mic.LISTENING && command -> preview.ifBlank { "请说指令，如「换行」「撤销」「切换到 Codex」「返回桌面」" }
                mic == Mic.LISTENING -> "正在听写 · 只预览，停止后可编辑"
                confirmSubmit -> "确认在当前窗口填写并按回车？请先检查远端光标"
                draft.message.isNotEmpty() -> draft.message
                !batch -> "旧主机无法校验焦点或回执，仅支持单行，请先确认光标"
                else -> "填写不附加回车 · Linux 会替换远端剪贴板"
            }
            Text(hint)
        }
        Row(horizontalArrangement = gap) {
            when {
                mic != Mic.IDLE -> {
                    Button(onClick = { stop() }, enabled = mic == Mic.LISTENING) { Text("停止") }
                    Button(onClick = { cancelVoice() }) { Text("取消") }
                }
                confirmSubmit && expanded -> {
                    Button(onClick = { confirmSubmit = false }) { Text("取消") }
                    Button(onClick = { send(true) }) { Text("确认回车") }
                }
                else -> {
                    Button(onClick = { start(false) }, enabled = !busy) {
                        Text(if (draft.text.isEmpty()) "听写" else "继续说")
                    }
                    Button(onClick = {
                        expanded = !expanded
                        confirmSubmit = false
                        if (expanded && caps?.windowMode == true) session.refreshWindows()
                    }) { Text(if (expanded) "收起" else "文本输入") }
                    if (expanded) {
                        Button(onClick = { draft = draft.undo() }, enabled = !busy && draft.previous != null) { Text("撤销") }
                        Button(onClick = { draft = draft.replace("") }, enabled = !busy && draft.text.isNotEmpty()) { Text("清空") }
                        Button(onClick = { send(false) }, enabled = !busy && canType && draft.text.isNotEmpty()) {
                            Text(if (batch) "填写" else "发送到远端")
                        }
                        if (batch && window != null && focused) {
                            Button(onClick = { confirmSubmit = true },
                                enabled = !busy && canType && Proto.validText(draft.text, id, true)) { Text("填写并回车") }
                        }
                    }
                }
            }
        }
        if (expanded && !busy && !confirmSubmit) {
            Row(horizontalArrangement = gap, verticalAlignment = Alignment.CenterVertically) {
                Button(onClick = { start(true) }) { Text("语音指令") }
                Button(onClick = { onZoom(!zoomed) }) { Text(if (zoomed) "还原窗口" else "放大窗口") }
                Button(onClick = { settings = true }) { Text("语音设置") }
            }
        }
    }
}

@Composable
private fun VoiceSettings(
    current: PcVoiceConfig?,
    shortcut: Boolean,
    sync: Boolean,
    onShortcut: (Boolean) -> Unit,
    onConfig: (PcVoiceConfig?) -> Unit,
    onClose: () -> Unit,
) {
    var endpoint by remember { mutableStateOf(current?.endpoint.orEmpty()) }
    var token by remember { mutableStateOf(current?.token.orEmpty()) }
    Text("听写来源 · 仅本次连接有效")
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(onClick = { onShortcut(!shortcut) }) {
            Text(if (shortcut) "按住 X / F8 说话 · 开" else "按住 X / F8 说话 · 关")
        }
        if (sync) Text("双向剪贴板已开启，请勿复制令牌")
    }
    Text("可选电脑识别 · 启用后录音发往下方 HTTPS 服务，令牌不写入磁盘")
    TextField(value = endpoint, onValueChange = { endpoint = it.trim() }, singleLine = true,
        modifier = Modifier.fillMaxWidth(0.8f), placeholder = { Text("https://你的域名/transcribe") })
    TextField(value = token, onValueChange = { token = it.trim() }, singleLine = true,
        modifier = Modifier.fillMaxWidth(0.8f), visualTransformation = PasswordVisualTransformation(),
        placeholder = { Text("访问令牌（至少 32 个字符）") })
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(onClick = { onClose() }) { Text("返回") }
        Button(onClick = { onConfig(null) }) { Text("使用头显听写") }
        Button(
            onClick = { onConfig(PcVoiceConfig(endpoint, token)) },
            enabled = token.length >= 32 && com.example.lrcdesktop.p3c9f2a17.speech.PcSpeech.validatedUrl(endpoint, token) != null,
        ) { Text("启用电脑识别") }
    }
}
