package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 剪贴板消息（0x37）线格式：对齐 crates/lrc-proto/src/message.rs。
 */
class ClipboardProtoTest {
    @Test
    fun clipboardSetLayoutMatchesRust() {
        val payload = Proto.clipboardText("中")
        assertEquals(MsgType.CLIPBOARD, payload[0].toInt() and 0xff)
        assertEquals(Proto.CLIPBOARD_SET, payload[1].toInt() and 0xff)
        // 中 = E4 B8 AD，长度 3（小端 u32）
        assertArrayEquals(
            byteArrayOf(0x37, 0x00, 0x03, 0x00, 0x00, 0x00, 0xE4.toByte(), 0xB8.toByte(), 0xAD.toByte()),
            payload,
        )
    }

    @Test
    fun clipboardDecodesUtf8() {
        val payload = Proto.clipboardText("hello 世界")
        val msg = Proto.parse(payload) as Incoming.Clipboard
        assertEquals(Proto.CLIPBOARD_SET, msg.kind)
        assertEquals("hello 世界", msg.text)
    }

    @Test
    fun clipboardRequiresExplicitOptIn() {
        assertTrue(!Proto.mobileControllerCaps().supports(FeatureBits.CLIPBOARD))
        assertTrue(Proto.mobileControllerCaps(clipboard = true).supports(FeatureBits.CLIPBOARD))
    }
}
