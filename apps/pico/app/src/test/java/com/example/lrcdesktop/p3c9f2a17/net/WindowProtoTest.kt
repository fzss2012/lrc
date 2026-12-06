package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/**
 * 窗口模式协议编解码单测（窗口模式规范 §10.1）。
 */
class WindowProtoTest {

    private fun windowListPayload(entries: List<WindowInfo>): ByteArray {
        val w = ByteWriter()
        w.u8(MsgType.WINDOW_LIST)
        w.u8(entries.size)
        for (e in entries) {
            w.u32(e.id.toInt())
            w.i32(e.x)
            w.i32(e.y)
            w.u32(e.width)
            w.u32(e.height)
            w.u8(e.flags)
            val title = e.title.toByteArray(Charsets.UTF_8)
            w.u16(title.size)
            w.bytes(title)
        }
        return w.toByteArray()
    }

    @Test
    fun windowListEmpty() {
        val msg = Proto.parse(windowListPayload(emptyList())) as Incoming.Windows
        assertTrue(msg.list.isEmpty())
    }

    @Test
    fun windowListSingleWithChineseTitle() {
        val src = WindowInfo(
            id = 0x1234_5678L,
            x = -120,
            y = 48,
            width = 1280,
            height = 720,
            flags = WindowFlags.FOCUSED or WindowFlags.TOPMOST,
            title = "记事本 — 无标题",
        )
        val msg = Proto.parse(windowListPayload(listOf(src))) as Incoming.Windows
        assertEquals(1, msg.list.size)
        val w = msg.list[0]
        assertEquals(0x1234_5678L, w.id)
        assertEquals(-120, w.x)
        assertEquals(48, w.y)
        assertEquals(1280, w.width)
        assertEquals(720, w.height)
        assertTrue(w.isFocused)
        assertTrue(w.isTopmost)
        assertFalse(w.isMinimized)
        assertFalse(w.isCrossDisplay)
        assertTrue(w.selectable)
        assertEquals("记事本 — 无标题", w.title)
    }

    @Test
    fun windowListMaxCount64() {
        val entries = (0 until 64).map {
            WindowInfo(it.toLong(), it, -it, 100 + it, 50 + it, if (it == 0) WindowFlags.FOCUSED else 0, "w" + it)
        }
        val msg = Proto.parse(windowListPayload(entries)) as Incoming.Windows
        assertEquals(64, msg.list.size)
        assertEquals(63L, msg.list[63].id)
        assertEquals("w63", msg.list[63].title)
    }

    @Test
    fun windowListCapabilities() {
        val w = WindowInfo(1, 0, 0, 800, 600, WindowFlags.MINIMIZED, "m")
        assertTrue(w.isMinimized)
        assertFalse(w.isFocused)
        // 跨显示器窗口不可选（规范 §5.2）
        val cross = WindowInfo(2, 0, 0, 800, 600, WindowFlags.CROSS_DISPLAY, "x")
        assertTrue(cross.isCrossDisplay)
        assertFalse(cross.selectable)
    }

    @Test
    fun windowListRejectsCountOver64() {
        val w = ByteWriter()
        w.u8(MsgType.WINDOW_LIST)
        w.u8(65)
        try {
            Proto.parse(w.toByteArray())
            fail("count > 64 应当被拒绝")
        } catch (_: ProtocolException) {
        }
    }

    @Test
    fun windowListRejectsTitleOver120Bytes() {
        val w = ByteWriter()
        w.u8(MsgType.WINDOW_LIST)
        w.u8(1)
        w.u32(1); w.i32(0); w.i32(0); w.u32(100); w.u32(100); w.u8(0)
        w.u16(121)
        w.bytes(ByteArray(121) { 'a'.code.toByte() })
        try {
            Proto.parse(w.toByteArray())
            fail("title > 120 字节应当被拒绝")
        } catch (_: ProtocolException) {
        }
    }

    @Test
    fun windowListTruncatedThrows() {
        val w = ByteWriter()
        w.u8(MsgType.WINDOW_LIST)
        w.u8(1)
        w.u32(1); w.i32(0); w.i32(0); w.u32(100); w.u32(100); w.u8(0); w.u16(5)
        try {
            Proto.parse(w.toByteArray())
            fail("截断的窗口记录应当抛 ProtocolException")
        } catch (_: ProtocolException) {
        }
    }

    @Test
    fun captureRectRoundtrip() {
        for (reason in 0..4) {
            val w = ByteWriter()
            w.u8(MsgType.CAPTURE_RECT)
            w.i32(-640)
            w.i32(-480)
            w.u32(1280)
            w.u32(720)
            w.u8(reason)
            val msg = Proto.parse(w.toByteArray()) as Incoming.CaptureRect
            assertEquals(-640, msg.rect.originX)
            assertEquals(-480, msg.rect.originY)
            assertEquals(1280, msg.rect.width)
            assertEquals(720, msg.rect.height)
            assertEquals(reason, msg.rect.reason)
            assertTrue(msg.rect.isValid)
        }
    }

    @Test
    fun captureRectInvalidViewport() {
        val zero = CaptureRectInfo(0, 0, 0, 720, CaptureRectInfo.REASON_SWITCH)
        assertFalse(zero.isValid)
        val tooBig = CaptureRectInfo(0, 0, 1280, 16385, CaptureRectInfo.REASON_RESIZE)
        assertFalse(tooBig.isValid)
        val boundary = CaptureRectInfo(0, 0, 16384, 1, CaptureRectInfo.REASON_OTHER)
        assertTrue(boundary.isValid)
    }

    @Test
    fun captureRectReasonText() {
        assertEquals("切换窗口", CaptureRectInfo(0, 0, 1, 1, CaptureRectInfo.REASON_SWITCH).reasonText())
        assertEquals("移动", CaptureRectInfo(0, 0, 1, 1, CaptureRectInfo.REASON_MOVE).reasonText())
        assertEquals("缩放", CaptureRectInfo(0, 0, 1, 1, CaptureRectInfo.REASON_RESIZE).reasonText())
        assertEquals("回桌面", CaptureRectInfo(0, 0, 1, 1, CaptureRectInfo.REASON_DESKTOP).reasonText())
        assertEquals("其他", CaptureRectInfo(0, 0, 1, 1, 9).reasonText())
    }

    @Test
    fun selectWindowEncodingThreeStates() {
        // 0 = 整桌面
        assertTrue(Proto.selectWindow(WindowTopic.DESKTOP).contentEquals(byteArrayOf(0x34, 0, 0, 0, 0)))
        // 具体 id：小端
        assertTrue(Proto.selectWindow(0x0A0B0C0DL).contentEquals(byteArrayOf(0x34, 0x0D, 0x0C, 0x0B, 0x0A)))
        // 0xFFFFFFFF = 刷新列表
        assertTrue(Proto.selectWindow(WindowTopic.REFRESH).contentEquals(byteArrayOf(0x34, -1, -1, -1, -1)))
    }

    @Test
    fun frameRateEncodingClamps() {
        assertTrue(Proto.frameRate(60).contentEquals(byteArrayOf(0x36, 60, 0)))
        assertTrue(Proto.frameRate(0).contentEquals(byteArrayOf(0x36, 1, 0)))
        assertTrue(Proto.frameRate(200).contentEquals(byteArrayOf(0x36, 120, 0)))
    }

    @Test
    fun selectWindowSentinelIncomingUnchanged() {
        // 窗口消息不是入站类型，解析未知类型时保持向后兼容（规范 §5.6）
        val unknown = Proto.parse(byteArrayOf(0x34, 1, 0, 0, 0))
        assertTrue(unknown is Incoming.Unknown)
        assertEquals(0x34, (unknown as Incoming.Unknown).type)
    }

    @Test
    fun windowInfoToStringDoesNotThrow() {
        val s = WindowInfo(1, 2, 3, 4, 5, 6, "t").toString()
        assertNotEquals("", s)
    }
}
