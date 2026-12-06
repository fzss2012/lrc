package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 音频通道 AudioFrame（0x15）线格式单测（Phase 1）。 */
class AudioProtoTest {

    @Test
    fun audioFrameRoundtripFields() {
        val data = byteArrayOf(0x7f, 0x16, 0x00)
        val w = ByteWriter()
        w.u8(MsgType.AUDIO_FRAME)
        w.u32(2222)
        w.u32(99)
        w.u8(1)
        w.u16(48000)
        w.u8(2)
        w.u32(data.size)
        w.bytes(data)
        val msg = Proto.parse(w.toByteArray()) as Incoming.Audio
        assertEquals(2222, msg.frame.tsMs)
        assertEquals(99, msg.frame.seq)
        assertTrue(msg.frame.isOpus)
        assertEquals(48000, msg.frame.sampleRate)
        assertEquals(2, msg.frame.channels)
        assertEquals(data.size, msg.frame.data.size)
        assertEquals(0x16, msg.frame.data[1].toInt() and 0xff)
    }

    @Test
    fun clientCapsDoesNotDeclareAudioWhilePaused() {
        // 音频代码保留，但 PICO MediaCodec Opus 解码器不出 PCM，暂不声明 AUDIO_OPUS
        assertFalse(Proto.mobileControllerCaps().audioOpus)
    }
}
