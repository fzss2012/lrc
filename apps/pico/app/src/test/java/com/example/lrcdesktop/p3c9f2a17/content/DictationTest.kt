package com.example.lrcdesktop.p3c9f2a17.content

import com.example.lrcdesktop.p3c9f2a17.net.*
import org.junit.Assert.*
import org.junit.Test

class DictationTest {
    @Test fun neverExecuteTheDraftOrDropItAfterUncertainDelivery() {
        val original = Draft("原文")
        val draft = original.append("清空输入")
        assertEquals("原文清空输入", draft.text)
        assertEquals(original.text, draft.undo().text)
        for (status in TextStatus.FOCUS_CHANGED..TextStatus.UNCERTAIN) {
            assertEquals(draft.text, draft.finish(status, true).text)
        }
        val cleared = draft.finish(TextStatus.OK, false)
        assertEquals("", cleared.text)
        assertEquals(draft.text, cleared.undo().text)
        assertEquals(draft.text, draft.replace("").undo().text)
    }

    @Test fun commandsNeverSendAndOnlyChooseUnambiguousAvailableWindows() {
        fun window(id: Long, flags: Int = 0) = WindowInfo(id, 0, 0, 600, 400, flags, "Codex $id")
        val one = window(1)
        val list = listOf(one, window(2, WindowFlags.MINIMIZED), window(3, WindowFlags.CROSS_DISPLAY))
        assertEquals(VoiceCommand.Switch(one), voiceCommand("切换到 codex。", list))
        assertTrue(voiceCommand("切换到 Codex", list + window(4)) is VoiceCommand.Error)
        for (phrase in listOf("确认回车", "发送", "请清空输入", "切换到")) {
            assertTrue(voiceCommand(phrase, list) is VoiceCommand.Error)
        }
        assertEquals(VoiceCommand.NewLine, voiceCommand("换行。", emptyList()))
    }
}
