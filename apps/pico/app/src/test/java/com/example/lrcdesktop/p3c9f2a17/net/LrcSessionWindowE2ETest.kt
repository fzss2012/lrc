package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * 无对端联调（窗口模式规范 §10.2）：本机回环 + 伪造被控端，跑通
 * “鉴权 → WINDOW_LIST → SELECT_WINDOW → CAPTURE_RECT → FULL 帧 → 回桌面”。
 */
class LrcSessionWindowE2ETest {

    private class Recording(screen: ScreenBuffer) : LrcSession.Listener {
        val screenRef = screen
        val connected = CountDownLatch(1)
        val selectTimeout = CountDownLatch(1)
        @Volatile var hello: ServerHello? = null
        @Volatile var path: Path? = null
        val windows = CopyOnWriteArrayList<List<WindowInfo>>()
        val viewportChanges = CopyOnWriteArrayList<CaptureRectInfo>()
        val windowAvailable = AtomicReference<Boolean?>(null)
        val frames = AtomicInteger(0)
        val disconnects = CopyOnWriteArrayList<String>()

        override fun onStatus(text: String) = Unit

        override fun onConnected(hello: ServerHello, path: Path) {
            this.hello = hello
            this.path = path
            screenRef.resize(hello.width, hello.height)
            connected.countDown()
        }

        override fun onCapabilities(caps: Caps) = Unit

        override fun onDisplays(list: List<DisplayInfo>) = Unit

        override fun onWindows(list: List<WindowInfo>) {
            windows.add(list)
        }

        override fun onWindowModeAvailable(available: Boolean) {
            windowAvailable.set(available)
        }

        override fun onViewportChanged(rect: CaptureRectInfo) {
            viewportChanges.add(rect)
        }

        override fun onWindowSelectTimeout() {
            selectTimeout.countDown()
        }

        override fun onFrameReady() {
            frames.incrementAndGet()
        }

        override fun onDisconnected(reason: String) {
            disconnects.add(reason)
        }
    }

    private fun startSession(peer: FakePeerServer): Triple<LrcSession, ScreenBuffer, Recording> {
        val screen = ScreenBuffer()
        val rec = Recording(screen)
        val session = LrcSession(
            endpoint = Endpoint("127.0.0.1:7801", 1),
            password = "1234",
            screen = screen,
            listener = rec,
            initialFrameRate = 60,
            linkFactory = { peer.clientLink },
            dispatcher = DirectDispatcher(),
        )
        session.start()
        assertTrue("握手应在 5 秒内完成", rec.connected.await(5, TimeUnit.SECONDS))
        return Triple(session, screen, rec)
    }

    @Test
    fun windowModeFullFlow() {
        val peer = FakePeerServer().start()
        try {
            val (session, screen, rec) = startSession(peer)
            assertEquals(Path.DIRECT_UDP, rec.path)
            assertEquals(1920, rec.hello!!.width)
            assertEquals(1080, rec.hello!!.height)

            // 1) 能力探测：收到 WINDOW_LIST → 窗口模式可用
            assertTrue("应收到窗口列表", awaitTrue(3000) { rec.windows.isNotEmpty() })
            assertEquals(true, rec.windowAvailable.get())
            val list = rec.windows.lastOrNull() ?: emptyList()
            assertEquals(2, list.size)
            assertEquals("记事本 — 无标题", list[0].title)
            assertTrue(list[1].isMinimized) // 最小化状态经 flags 下发

            // 2) 选窗口 → CAPTURE_RECT → 视口重建 → FULL 帧
            session.selectWindow(100)
            assertTrue(
                "视口应切到 64x48 并回调 onViewportChanged",
                awaitTrue(4000) {
                    screen.viewport() == (FakePeerServer.WINDOW_W to FakePeerServer.WINDOW_H) &&
                        rec.viewportChanges.isNotEmpty()
                },
            )
            assertEquals(CaptureRectInfo.REASON_SWITCH, rec.viewportChanges.last().reason)
            assertEquals(FakePeerServer.WINDOW_W * FakePeerServer.WINDOW_H, screen.pixels.size)
            assertTrue("切换后应继续收到帧", awaitTrue(3000) { rec.frames.get() > 0 })

            // 3) 协议侧断言：SELECT_WINDOW 小端编码正确，CAPTURE_RECT 之后补发 REQUEST_FULL
            assertTrue("对端应收到 SELECT_WINDOW(100)", awaitTrue(3000) { peer.selectWindowIds().contains(100L) })
            val requestFulls = peer.receivedTypes().count { it == MsgType.REQUEST_FULL }
            assertTrue("首连 + CAPTURE_RECT 后应至少发两次 REQUEST_FULL，实际 " + requestFulls, requestFulls >= 2)
            assertTrue("应发送 FRAME_RATE 提示", peer.receivedTypes().contains(MsgType.FRAME_RATE))
            assertTrue("应发送 VideoAck", awaitTrue(3000) { peer.receivedTypes().contains(MsgType.VIDEO_ACK) })

            // 4) 回桌面 → CAPTURE_RECT(reason=3) → 视口恢复
            session.selectWindow(0)
            assertTrue(
                "视口应回到 1920x1080",
                awaitTrue(4000) {
                    screen.viewport() == (1920 to 1080) && rec.viewportChanges.lastOrNull()?.reason == CaptureRectInfo.REASON_DESKTOP
                },
            )
            assertEquals(CaptureRectInfo.REASON_DESKTOP, rec.viewportChanges.last().reason)
            assertTrue(awaitTrue(3000) { peer.selectWindowIds().contains(0L) })

            session.stop()
            assertTrue("stop 后应回调断开", awaitTrue(3000) { rec.disconnects.isNotEmpty() })
        } finally {
            peer.close()
        }
    }

    @Test
    fun capabilityProbeReportsUnsupportedWhenPeerSilent() {
        val peer = FakePeerServer(noWindowList = true).start()
        try {
            val (session, _, rec) = startSession(peer)
            // 规范 §5.6：1 秒内未收到 WINDOW_LIST → 对端不支持窗口模式
            assertTrue("应回调 onWindowModeAvailable(false)", awaitTrue(3000) { rec.windowAvailable.get() == false })
            assertTrue(rec.windows.isEmpty())
            session.stop()
        } finally {
            peer.close()
        }
    }

    @Test
    fun invalidCaptureRectIsIgnored() {
        val peer = FakePeerServer(sendBadCaptureRect = true).start()
        try {
            val (session, screen, rec) = startSession(peer)
            Thread.sleep(1200)
            // 规范 §9：非法 viewport 忽略，保持当前视口，不崩溃、不断流
            assertEquals(1920 to 1080, screen.viewport())
            assertTrue(rec.disconnects.isEmpty())
            assertEquals(Path.DIRECT_UDP, rec.path)
            session.stop()
        } finally {
            peer.close()
        }
    }

    @Test
    fun selectWindowTimeoutNotifiedAfter3s() {
        val peer = FakePeerServer(ignoreSelectWindow = true).start()
        try {
            val (session, _, rec) = startSession(peer)
            assertTrue("应收到窗口列表", awaitTrue(3000) { rec.windows.isNotEmpty() })
            session.selectWindow(100)
            assertTrue(
                "3 秒内没有 CAPTURE_RECT 应回调 onWindowSelectTimeout",
                rec.selectTimeout.await(8, TimeUnit.SECONDS),
            )
            // 视口保持不变
            assertEquals(1920 to 1080, session.let { rec.screenRef.viewport() })
            session.stop()
        } finally {
            peer.close()
        }
    }

    @Test
    fun windowSelectToUnknownIdStillGetsRefreshableList() {
        val peer = FakePeerServer().start()
        try {
            val (session, _, rec) = startSession(peer)
            assertTrue(awaitTrue(3000) { rec.windows.isNotEmpty() })
            // 刷新列表：SELECT_WINDOW(0xFFFFFFFF) 后对端重发 WINDOW_LIST
            val before = rec.windows.size
            session.refreshWindows()
            assertTrue("刷新后应再收到 WINDOW_LIST", awaitTrue(3000) { rec.windows.size > before })
            assertTrue(peer.selectWindowIds().contains(WindowTopic.REFRESH))
            session.stop()
        } finally {
            peer.close()
        }
    }

    @Test
    fun directPathReportsLinkStats() {
        val peer = FakePeerServer().start()
        try {
            val (session, _, rec) = startSession(peer)
            assertNotNull(session)
            assertNotNull("P2P 直连应返回链路统计", session.stats())
            assertEquals(Path.DIRECT_UDP, session.path())
            assertFalse(rec.disconnects.isNotEmpty())
            session.stop()
        } finally {
            peer.close()
        }
    }
}
