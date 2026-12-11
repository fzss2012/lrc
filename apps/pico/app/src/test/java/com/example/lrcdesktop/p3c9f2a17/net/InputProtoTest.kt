package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * PICO 输入事件线格式（对齐 crates/lrc-proto/src/input.rs）。
 * KeyUnicode 是语音听写/输入法把文字送到被控端的唯一通道。
 */
class InputProtoTest {
    @Test
    fun keyUnicodeLayoutMatchesRust() {
        val payload = Proto.input(InputEvent.KeyUnicode(0x4e2d, true))
        assertEquals(MsgType.INPUT_EVENT, payload[0].toInt() and 0xff)
        assertArrayEquals(
            byteArrayOf(0x20, 0x04, 0x2d, 0x4e, 0x00, 0x00, 0x01),
            payload,
        )
    }

    @Test
    fun keyUnicodeReleaseFlag() {
        val payload = Proto.input(InputEvent.KeyUnicode(0x41, false))
        assertArrayEquals(
            byteArrayOf(0x20, 0x04, 0x41, 0x00, 0x00, 0x00, 0x00),
            payload,
        )
    }

    @Test
    fun clientCapsDeclaresKeyboardAndIme() {
        val caps = Proto.mobileControllerCaps()
        assertTrue(caps.supports(FeatureBits.KEYBOARD))
        assertTrue(caps.supports(FeatureBits.IME))
    }
}
