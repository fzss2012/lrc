package com.example.lrcdesktop.p3c9f2a17.net

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.Log
import com.github.luben.zstd.Zstd

/** 像素脏区（左上闭、右下开）。 */
class DirtyRegion(var left: Int = Int.MAX_VALUE, var top: Int = Int.MAX_VALUE, var right: Int = -1, var bottom: Int = -1) {
    val isEmpty: Boolean get() = right <= left || bottom <= top
    fun reset() { left = Int.MAX_VALUE; top = Int.MAX_VALUE; right = -1; bottom = -1 }
    fun add(x: Int, y: Int, w: Int, h: Int) {
        if (w <= 0 || h <= 0) return
        if (x < left) left = x
        if (y < top) top = y
        if (x + w > right) right = x + w
        if (y + h > bottom) bottom = y + h
    }
}

/**
 * 被控端帧空间像素缓冲。
 *
 * 会话线程解码只写 [_pixels]；UI 线程经 [flushToBitmap] 同步到 Bitmap 后再绘制，
 * 避免解码与绘制同时碰同一个 Bitmap。
 *
 * 视口切换（窗口模式 CAPTURE_RECT）发生在会话线程，而 UI 线程可能正在 flush——
 * 两者用同一把锁保护「宽高 + pixels 引用 + bitmap 引用」的读取，锁粒度是单帧级别，
 * 不引入额外拷贝（窗口模式规范 §7.1）。
 */
class ScreenBuffer {
    private val lock = Any()

    private var _width = 0
    private var _height = 0
    private var _pixels = IntArray(0)
    private var _bitmap: Bitmap? = null

    private var scratch = IntArray(0)
    private var byteScratch = ByteArray(0)

    /** 当前视口宽（物理像素）。 */
    val width: Int get() = synchronized(lock) { _width }

    /** 当前视口高（物理像素）。 */
    val height: Int get() = synchronized(lock) { _height }

    /** 当前视口像素（仅解码线程在锁内直接使用，UI 侧请用 [bitmap]）。 */
    val pixels: IntArray
        get() = synchronized(lock) { _pixels }

    fun viewport(): Pair<Int, Int> = synchronized(lock) { _width to _height }

    /**
     * 设置帧空间尺寸（窗口模式视口切换）。尺寸变化时重建 pixels 与 Bitmap，并清空脏区由调用方负责。
     *
     * 旧 Bitmap 不做 recycle：UI 线程可能正持有它绘制这一帧，交给 GC 处理更安全
     * （视口切换是低频事件，不会触发「每帧 createBitmap」的反模式）。
     *
     * @return true = 尺寸发生变化
     */
    fun setViewport(w: Int, h: Int): Boolean {
        if (w !in 1..WindowTopic.MAX_VIEWPORT || h !in 1..WindowTopic.MAX_VIEWPORT) {
            Log.w("lrc", "非法视口 " + w + "x" + h + "，忽略")
            return false
        }
        synchronized(lock) {
            if (w == _width && h == _height && _pixels.isNotEmpty()) return false
            _width = w
            _height = h
            _pixels = IntArray(w * h)
            _bitmap = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)?.also { it.eraseColor(0xff000000.toInt()) }
            return true
        }
    }

    /** [setViewport] 的旧名字，保留给握手回调使用。 */
    fun resize(w: Int, h: Int) {
        setViewport(w, h)
    }

    fun bitmap(): Bitmap? = synchronized(lock) { _bitmap }

    fun flushToBitmap(region: DirtyRegion) {
        if (region.isEmpty) return
        synchronized(lock) {
            val bmp = _bitmap ?: return
            val w = _width
            val h = _height
            if (w <= 0 || h <= 0 || _pixels.size < w * h) return
            val left = region.left.coerceIn(0, w)
            val top = region.top.coerceIn(0, h)
            val right = region.right.coerceIn(left, w)
            val bottom = region.bottom.coerceIn(top, h)
            if (right <= left || bottom <= top) return
            bmp.setPixels(_pixels, top * w + left, w, left, top, right - left, bottom - top)
        }
    }

    /**
     * 视频通道整帧写入（MediaCodec 解码结果）。
     *
     * 尺寸必须与当前视口一致（窗口模式切走后 host 不会再发 VideoAu）；不一致直接丢弃，
     * 避免把桌面尺寸的帧写进窗口视口。
     */
    fun applyFullPixels(src: IntArray): Boolean {
        synchronized(lock) {
            val w = _width
            val h = _height
            if (w <= 0 || h <= 0 || src.size != w * h) return false
            System.arraycopy(src, 0, _pixels, 0, src.size)
            _bitmap?.setPixels(_pixels, 0, w, 0, 0, w, h)
            return true
        }
    }

    /** 解码一帧增量，返回是否整帧重建。会与视口切换、[flushToBitmap] 互斥。 */
    fun applyFrame(frame: VideoFrame): Boolean {
        val bs = frame.blockSize
        val bx = frame.blocksX
        if (bs <= 0 || bx <= 0 || frame.blocksY <= 0) return false
        synchronized(lock) {
            if (_width <= 0 || _height <= 0) return false
            val blockCount = frame.blockCount
            for (entry in frame.entries) {
                val idx = entry.idx
                if (idx < 0 || idx >= blockCount) continue
                val gx = idx % bx
                val gy = idx / bx
                val x = gx * bs
                val y = gy * bs
                val w = minOf(bs, _width - x)
                val h = minOf(bs, _height - y)
                if (w <= 0 || h <= 0) continue
                decodeBlock(entry, x, y, w, h)
            }
            return frame.isFull
        }
    }

    private fun decodeBlock(entry: BlockEntry, x: Int, y: Int, w: Int, h: Int) {
        val data = entry.data
        when (entry.codec) {
            CodecTag.RAW -> blitBgra(data, 0, x, y, w, h)
            CodecTag.JPEG -> decodeJpeg(data, x, y, w, h)
            CodecTag.LOSSLESS -> decodeLossless(data, x, y, w, h)
            else -> Log.w("lrc", "unknown codec " + entry.codec)
        }
    }

    private fun blitBgra(src: ByteArray, offset: Int, x: Int, y: Int, w: Int, h: Int) {
        var o = offset
        for (row in 0 until h) {
            var d = (y + row) * _width + x
            for (col in 0 until w) {
                val b = src[o].toInt() and 0xff
                val g = src[o + 1].toInt() and 0xff
                val r = src[o + 2].toInt() and 0xff
                val a = src[o + 3].toInt() and 0xff
                _pixels[d++] = (a shl 24) or (r shl 16) or (g shl 8) or b
                o += 4
            }
        }
    }

    private fun decodeJpeg(data: ByteArray, x: Int, y: Int, w: Int, h: Int) {
        if (data.size < 5) return
        val dw = (data[1].toInt() and 0xff) or ((data[2].toInt() and 0xff) shl 8)
        val dh = (data[3].toInt() and 0xff) or ((data[4].toInt() and 0xff) shl 8)
        if (dw != w || dh != h) return
        val opts = BitmapFactory.Options().apply {
            inPreferredConfig = Bitmap.Config.ARGB_8888
            inMutable = false
        }
        val tile = BitmapFactory.decodeByteArray(data, 5, data.size - 5, opts) ?: return
        if (tile.width != w || tile.height != h) {
            tile.recycle()
            return
        }
        if (scratch.size < w * h) scratch = IntArray(w * h)
        tile.getPixels(scratch, 0, w, 0, 0, w, h)
        tile.recycle()
        for (row in 0 until h) {
            System.arraycopy(scratch, row * w, _pixels, (y + row) * _width + x, w)
        }
    }

    private fun decodeLossless(data: ByteArray, x: Int, y: Int, w: Int, h: Int) {
        if (data.size < 5) return
        val mode = data[0].toInt() and 0xff
        val dw = (data[1].toInt() and 0xff) or ((data[2].toInt() and 0xff) shl 8)
        val dh = (data[3].toInt() and 0xff) or ((data[4].toInt() and 0xff) shl 8)
        if (dw != w || dh != h) return
        when (mode) {
            0, 1 -> {
                val rawLen = w * h * 4
                if (byteScratch.size < rawLen) byteScratch = ByteArray(rawLen)
                val n = Zstd.decompress(byteScratch, data.copyOfRange(5, data.size))
                if (n.toInt() != rawLen) return
                if (mode == 0) undoPredict(byteScratch, w * 4, h)
                blitBgra(byteScratch, 0, x, y, w, h)
            }
            2, 3 -> {
                val capacity = 2 + 256 * 4 + w * h
                if (byteScratch.size < capacity) byteScratch = ByteArray(capacity)
                val n = Zstd.decompress(byteScratch, data.copyOfRange(5, data.size))
                decodePalette(byteScratch, n.toInt(), mode, x, y, w, h)
            }
        }
    }

    private fun undoPredict(buf: ByteArray, rowBytes: Int, h: Int) {
        for (row in 0 until h) {
            val start = row * rowBytes
            for (i in 4 until rowBytes) {
                buf[start + i] = (buf[start + i].toInt() + buf[start + i - 1].toInt()).toByte()
            }
        }
    }

    private fun decodePalette(buf: ByteArray, len: Int, mode: Int, x: Int, y: Int, w: Int, h: Int) {
        if (len < 2) return
        val colors = (buf[0].toInt() and 0xff) or ((buf[1].toInt() and 0xff) shl 8)
        if (colors <= 0) return
        var p = 2
        if (len < p + colors * 4) return
        val palette = IntArray(colors)
        for (i in 0 until colors) {
            val b = buf[p].toInt() and 0xff
            val g = buf[p + 1].toInt() and 0xff
            val r = buf[p + 2].toInt() and 0xff
            val a = buf[p + 3].toInt() and 0xff
            palette[i] = (a shl 24) or (r shl 16) or (g shl 8) or b
            p += 4
        }
        if (mode == 2) {
            if (len < p + w * h) return
            for (row in 0 until h) {
                var d = (y + row) * _width + x
                var s = p + row * w
                for (col in 0 until w) {
                    val idx = buf[s++].toInt() and 0xff
                    _pixels[d++] = palette[idx]
                }
            }
        } else {
            val rowBytes = (w + 1) / 2
            if (len < p + rowBytes * h) return
            for (row in 0 until h) {
                var d = (y + row) * _width + x
                var s = p + row * rowBytes
                var col = 0
                while (col < w) {
                    val byte = buf[s++].toInt() and 0xff
                    _pixels[d++] = palette[byte and 0x0f]
                    if (col + 1 < w) _pixels[d++] = palette[(byte ushr 4) and 0x0f]
                    col += 2
                }
            }
        }
    }
}
