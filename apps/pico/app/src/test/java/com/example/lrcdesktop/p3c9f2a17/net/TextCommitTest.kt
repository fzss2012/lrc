package com.example.lrcdesktop.p3c9f2a17.net

import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.*
import org.junit.Test

class TextCommitTest {
    @Test fun wireMatchesRustAndPreservesUnicode() {
        val frame = Proto.textCommit(1, 0x80000002L, true, "中🙂")
        assertArrayEquals(
            byteArrayOf(0x21, 1, 0, 0, 0, 2, 0, 0, -128, 1, 7, 0, 0, 0) + "中🙂".toByteArray(),
            frame,
        )
        assertEquals(Incoming.TextResult(27, TextStatus.UNCERTAIN), Proto.parse(byteArrayOf(0x22, 27, 0, 0, 0, 4)))
        for (bad in listOf(byteArrayOf(0x22), byteArrayOf(0x22, 1, 0, 0, 0, 5), byteArrayOf(0x22, 1, 0, 0, 0, 0, 0))) {
            assertThrows(ProtocolException::class.java) { Proto.parse(bad) }
        }
    }

    @Test fun submitRequiresWindowAndSingleLine() {
        assertFalse(Proto.validText("test", 0, true))
        assertFalse(Proto.validText("test", WindowTopic.REFRESH, false))
        for (text in listOf("a\nb", "a\tb")) {
            assertTrue(Proto.validText(text, 0, false))
            assertFalse(Proto.validText(text, 12, true))
        }
        for (text in listOf("", "a\r", "a\u0000", "a\u007f", "🙂".repeat(4097))) {
            assertFalse(Proto.validText(text, 3, false))
        }
        assertTrue(Proto.validText("🙂".repeat(4096), 3, true))
    }

    private fun open(peer: FakePeerServer): LrcSession = LrcSession(
        Endpoint("127.0.0.1:7801", 1), "1234", ScreenBuffer(),
        object : LrcSession.Listener {
            override fun onStatus(text: String) {}
            override fun onConnected(hello: ServerHello, path: Path) {}
            override fun onDisplays(list: List<DisplayInfo>) {}
            override fun onWindows(list: List<WindowInfo>) {}
            override fun onWindowModeAvailable(available: Boolean) {}
            override fun onViewportChanged(rect: CaptureRectInfo) {}
            override fun onWindowSelectTimeout() {}
            override fun onFrameReady() {}
            override fun onDisconnected(reason: String) {}
        },
        linkFactory = { peer.clientLink },
        dispatcher = DirectDispatcher(),
    ).apply {
        start()
        assertTrue(awaitTrue(4000) { hostCaps != null })
    }

    @Test fun oneRequestAtATimeAndOnlyMatchingResultCompletes() = runBlocking {
        FakePeerServer(hostFeatures = FeatureBits.TEXT_COMMIT or FeatureBits.WINDOW_MODE).start().use { peer ->
            val session = open(peer)
            try {
                val caps = peer.received.first { it[0].toInt() == MsgType.CLIENT_CAPS }
                assertTrue(ByteReader(caps).run { u8(); u32() and FeatureBits.CLIPBOARD == 0 })
                session.selectWindow(100)
                assertTrue(awaitTrue(3000) { peer.receivedTypes().count { it == MsgType.REQUEST_FULL } >= 2 })
                val text = "中文🙂".repeat(300)
                val first = async { session.commitText(100, text, false) }
                withTimeout(3000) { while (MsgType.TEXT_COMMIT !in peer.receivedTypes()) delay(10) }
                val sent = peer.received.first { it[0].toInt() == MsgType.TEXT_COMMIT }
                assertArrayEquals(Proto.textCommit(1, 100, false, text), sent)
                assertEquals(TextStatus.UNAVAILABLE, session.commitText(100, text, true))
                peer.replyToText(99, TextStatus.OK)
                peer.replyToText(1, TextStatus.FOCUS_CHANGED)
                assertEquals(TextStatus.FOCUS_CHANGED, first.await())
                val second = async { session.commitText(100, "第二次", true) }
                withTimeout(3000) { while (peer.receivedTypes().count { it == MsgType.TEXT_COMMIT } != 2) delay(10) }
                peer.replyToText(1, TextStatus.INVALID)
                peer.replyToText(2, TextStatus.OK)
                assertEquals(TextStatus.OK, second.await())
                assertFalse(MsgType.INPUT_EVENT in peer.receivedTypes())
                assertFalse(MsgType.CLIPBOARD in peer.receivedTypes())
            } finally {
                session.stop()
            }
        }
    }

    @Test fun rejectsReadOnlyAndLegacyHosts() = runBlocking {
        for (features in listOf(FeatureBits.IME, FeatureBits.TEXT_COMMIT or FeatureBits.VIEW_ONLY)) {
            FakePeerServer(hostFeatures = features).start().use { peer ->
                val session = open(peer)
                try {
                    assertEquals(TextStatus.UNAVAILABLE, session.commitText(0, "文字", false))
                    assertFalse(MsgType.TEXT_COMMIT in peer.receivedTypes())
                } finally {
                    session.stop()
                }
            }
        }
    }
}
