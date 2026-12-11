package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 文本输入链路（PICO 串流页「文本输入」→ KeyUnicode）：用回环伪造被控端验证
 * LrcSession.sendText 真的把码点按 down/up 发上线，而不是只停留在 UI 状态。
 */
class TextInputE2ETest {

    @Test
    fun sendTextEmitsKeyUnicodeDownUp() {
        val peer = FakePeerServer().start()
        val screen = ScreenBuffer()
        val session = LrcSession(
            endpoint = Endpoint("127.0.0.1:7801", 1),
            password = "1234",
            screen = screen,
            listener = object : LrcSession.Listener {
                override fun onStatus(text: String) = Unit
                override fun onConnected(hello: ServerHello, path: Path) = Unit
                override fun onDisplays(list: List<DisplayInfo>) = Unit
                override fun onWindows(list: List<WindowInfo>) = Unit
                override fun onWindowModeAvailable(available: Boolean) = Unit
                override fun onViewportChanged(rect: CaptureRectInfo) = Unit
                override fun onWindowSelectTimeout() = Unit
                override fun onFrameReady() = Unit
                override fun onDisconnected(reason: String) = Unit
            },
            initialFrameRate = 30,
            linkFactory = { peer.clientLink },
            dispatcher = DirectDispatcher(),
        )
        try {
            session.start()
            assertTrue(
                "握手后应发 REQUEST_FULL，说明链路已就绪",
                awaitTrue(5000) { peer.receivedTypes().contains(MsgType.REQUEST_FULL) },
            )

            session.sendText("中a")
            assertTrue(
                "对端应收到 4 条 KeyUnicode（中 down/up + a down/up）",
                awaitTrue(2000) {
                    peer.received.count { decodeUnicode(it) != null } >= 4
                },
            )
            val events = peer.received.mapNotNull { decodeUnicode(it) }
            assertEquals(
                listOf(0x4e2d to true, 0x4e2d to false, 0x61 to true, 0x61 to false),
                events,
            )
        } finally {
            session.stop()
            peer.close()
        }
    }

    /** [0x20][kind=4][u32 码点小端][down]。 */
    private fun decodeUnicode(msg: ByteArray): Pair<Int, Boolean>? {
        if (msg.size != 7) return null
        if ((msg[0].toInt() and 0xff) != MsgType.INPUT_EVENT) return null
        if ((msg[1].toInt() and 0xff) != 4) return null
        val cp = (msg[2].toInt() and 0xff) or
            ((msg[3].toInt() and 0xff) shl 8) or
            ((msg[4].toInt() and 0xff) shl 16) or
            ((msg[5].toInt() and 0xff) shl 24)
        return cp to (msg[6].toInt() != 0)
    }
}

