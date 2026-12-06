package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 视口切换单测（窗口模式规范 §7.1 / §10.1）。
 *
 * 纯 JVM：android.graphics.Bitmap 在 returnDefaultValues 下返回 null，
 * [ScreenBuffer] 已做空值兼容，因此这里只断言像素缓冲与视口语义。
 */
class ScreenBufferViewportTest {

    @Test
    fun setViewportRebuildsPixels() {
        val b = ScreenBuffer()
        assertTrue(b.setViewport(800, 600))
        assertEquals(800, b.width)
        assertEquals(600, b.height)
        assertEquals(800 * 600, b.pixels.size)
        assertEquals(800 to 600, b.viewport())
    }

    @Test
    fun setViewportSameSizeReturnsFalse() {
        val b = ScreenBuffer()
        assertTrue(b.setViewport(640, 480))
        assertFalse(b.setViewport(640, 480))
    }

    @Test
    fun setViewportInvalidIgnored() {
        val b = ScreenBuffer()
        b.setViewport(640, 480)
        assertFalse(b.setViewport(0, 480))
        assertFalse(b.setViewport(640, 0))
        assertFalse(b.setViewport(640, 16385))
        assertFalse(b.setViewport(16385, 480))
        assertEquals(640, b.width)
        assertEquals(480, b.height)
        assertEquals(640 * 480, b.pixels.size)
    }

    @Test
    fun setViewportReplacesPixelBuffer() {
        val b = ScreenBuffer()
        b.setViewport(10, 10)
        val old = b.pixels
        b.setViewport(20, 10)
        assertNotSame(old, b.pixels)
        assertEquals(200, b.pixels.size)
    }

    @Test
    fun resizeAliasKeepsWorking() {
        val b = ScreenBuffer()
        b.resize(320, 240)
        assertEquals(320, b.width)
        assertEquals(240, b.height)
    }

    @Test
    fun flushEmptyRegionIsNoOp() {
        val b = ScreenBuffer()
        b.setViewport(16, 16)
        // Bitmap 为 null（JVM 单测），不应崩溃
        b.flushToBitmap(DirtyRegion())
        b.flushToBitmap(DirtyRegion().apply { add(4, 4, 4, 4) })
    }

    private fun rawFrame(blocksX: Int, blocksY: Int, blockSize: Int, bgra: ByteArray): VideoFrame {
        val entries = ArrayList<BlockEntry>()
        for (i in 0 until blocksX * blocksY) entries.add(BlockEntry(i, CodecTag.RAW, bgra))
        return VideoFrame(1, FrameFlags.FULL, 0, blockSize, blocksX, blocksY, entries)
    }

    @Test
    fun applyRawFrameWritesPixels() {
        val b = ScreenBuffer()
        b.setViewport(8, 8)
        // BGRA：B=0, G=0, R=255, A=255 → ARGB 0xFFFF0000
        val bgra = byteArrayOf(0, 0, -1, -1)
        val block = ByteArray(4 * 4 * 4)
        for (p in 0 until 16) System.arraycopy(bgra, 0, block, p * 4, 4)
        val full = b.applyFrame(rawFrame(2, 2, 4, block))
        assertTrue(full)
        assertEquals(-65536, b.pixels[0]) // 0xFFFF0000
        assertEquals(-65536, b.pixels[63])
    }

    @Test
    fun applyFrameClipsBlocksOutsideViewport() {
        val b = ScreenBuffer()
        b.setViewport(5, 5)
        val block = ByteArray(4 * 4 * 4) { 1 }
        // 4 个 4x4 块覆盖 8x8，但视口只有 5x5：越界块必须被裁剪
        b.applyFrame(rawFrame(2, 2, 4, block))
        assertEquals(25, b.pixels.size)
    }

    @Test
    fun dirtyRegionUnionAndReset() {
        val d = DirtyRegion()
        assertTrue(d.isEmpty)
        d.add(10, 20, 30, 40)
        d.add(0, 0, 5, 5)
        assertEquals(0, d.left)
        assertEquals(0, d.top)
        assertEquals(40, d.right)
        assertEquals(60, d.bottom)
        d.reset()
        assertTrue(d.isEmpty)
    }

    @Test
    fun applyFullPixelsCopiesAndRejectsWrongSize() {
        val b = ScreenBuffer()
        assertFalse(b.applyFullPixels(IntArray(0)))
        b.setViewport(3, 2)
        val px = intArrayOf(1, 2, 3, 4, 5, 6)
        assertTrue(b.applyFullPixels(px))
        assertEquals(1, b.pixels[0])
        assertEquals(6, b.pixels[5])
        assertFalse(b.applyFullPixels(intArrayOf(1, 2, 3)))
        assertEquals(4, b.pixels[3])
    }
}
