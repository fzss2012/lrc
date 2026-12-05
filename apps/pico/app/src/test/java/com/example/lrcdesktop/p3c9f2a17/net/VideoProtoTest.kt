package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** 视频通道 VideoAu（0x14）线格式单测（Phase 1）。 */
class VideoProtoTest {

    @Test
    fun videoAuRoundtripFields() {
        val data = byteArrayOf(1, 2, 3, 4, 5)
        val w = ByteWriter()
        w.u8(MsgType.VIDEO_AU)
        w.u32(12345)
        w.u32(777)
        w.u8(CodecTag.H264)
        w.u8(1)
        w.u32(data.size)
        w.bytes(data)
        val msg = Proto.parse(w.toByteArray()) as Incoming.Au
        assertEquals(12345, msg.au.tsMs)
        assertEquals(777, msg.au.seq)
        assertEquals(CodecTag.H264.toInt(), msg.au.codec.toInt())
        assertEquals(1, msg.au.flags)
        assertEquals(data.size, msg.au.data.size)
        assertEquals(3, msg.au.data[2].toInt())
        assertTrue((msg.au.flags and 1) != 0)
    }

    @Test
    fun clientCapsDeclaresH264Video() {
        val caps = Proto.mobileControllerCaps()
        assertTrue(caps.supports(FeatureBits.VIDEO_H264))
        assertTrue((caps.codecMask and CodecBits.H264) != 0)
        assertEquals(CodecBits.H264, caps.preferredVideoCodec)
    }
}
