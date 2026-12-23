package com.example.lrcdesktop.p3c9f2a17.content

import com.example.lrcdesktop.p3c9f2a17.net.TextStatus
import com.example.lrcdesktop.p3c9f2a17.net.WindowInfo

/** 会话内按窗口保存，不写入磁盘。每次最终听写、清空、成功输入均可撤销一次。 */
internal data class Draft(
    val text: String = "",
    val previous: String? = null,
    val message: String = "",
) {
    fun edit(value: String) = copy(text = value, message = "")
    fun replace(value: String) = Draft(value, text)
    fun append(segment: String) = replace(text + segment)
    fun undo() = previous?.let { Draft(it) } ?: copy(message = "没有可以撤销的内容")

    fun finish(status: Int, submit: Boolean): Draft = when (status) {
        TextStatus.OK -> replace("").copy(message = if (submit) "主机已输入并回车" else "主机已执行输入")
        TextStatus.FOCUS_CHANGED -> copy(message = "目标失焦，请重新点击远端输入框")
        TextStatus.UNAVAILABLE -> copy(message = "主机暂时无法输入，请检查窗口和控制权限")
        TextStatus.INVALID -> copy(message = "主机拒绝了这段内容，请检查文本")
        else -> copy(message = "输入结果不确定，请先核对远端，避免重复发送")
    }
}

/** 只从“指令”入口解析完整的最终结果。没有发送、回车或执行命令的语音入口。 */
internal sealed interface VoiceCommand {
    data object NewLine : VoiceCommand
    data object Undo : VoiceCommand
    data object Clear : VoiceCommand
    data object Desktop : VoiceCommand
    data object Continue : VoiceCommand
    data object ZoomIn : VoiceCommand
    data object ZoomOut : VoiceCommand
    data class Switch(val window: WindowInfo) : VoiceCommand
    data class Error(val reason: String) : VoiceCommand
}

internal fun voiceCommand(spoken: String, windows: List<WindowInfo>): VoiceCommand {
    val phrase = spoken.trim().trimEnd('。', '！', '？', '.', '!', '?', '，', ',').trim()
    return when (phrase) {
        "换行" -> VoiceCommand.NewLine
        "删除上一句", "撤销" -> VoiceCommand.Undo
        "清空输入" -> VoiceCommand.Clear
        "返回桌面" -> VoiceCommand.Desktop
        "继续听写" -> VoiceCommand.Continue
        "放大窗口" -> VoiceCommand.ZoomIn
        "还原窗口", "缩小窗口" -> VoiceCommand.ZoomOut
        else -> {
            val target = phrase.removePrefix("切换到").trim()
            if (target == phrase || target.isEmpty()) return VoiceCommand.Error("未识别指令")
            val matches = windows.filter {
                it.selectable && !it.isMinimized && it.title.contains(target, ignoreCase = true)
            }
            when (matches.size) {
                0 -> VoiceCommand.Error("未找到可用窗口，请打开窗口列表")
                1 -> VoiceCommand.Switch(matches.single())
                else -> VoiceCommand.Error("多个窗口匹配，请在窗口列表中选择")
            }
        }
    }
}
