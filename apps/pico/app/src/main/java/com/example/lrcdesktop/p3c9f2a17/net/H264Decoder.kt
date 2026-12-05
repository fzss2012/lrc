package com.example.lrcdesktop.p3c9f2a17.net

import android.graphics.ImageFormat
import android.media.Image
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors

/**
 * H.264 Annex-B → ARGB 帧（MediaCodec 硬解 + CPU YUV 转换）。
 *
 * 不用 ImageReader/Surface：PICO OS 6.3 上 MediaCodec 的 Surface 输出经 ImageReader.getPlanes()
 * 会触发 JNI abort（NewDirectByteBuffer nullptr, 2026-12-05 真机踩坑）。改为无 Surface 的
 * ByteBuffer 输出 + getOutputImage（COLOR_FormatYUV420Flexible）直接读 Image 平面。
 *
 * 只服务桌面模式：窗口模式 v1 由 host 强制回块模式，不会发 VideoAu。
 */
class H264Decoder(
    private val width: Int,
    private val height: Int,
    private val onFrame: (IntArray) -> Unit,
) : AutoCloseable {
    private val lock = Any()
    private val startLock = Any()
    private val thread = HandlerThread("lrc-h264").apply { start() }
    private val handler = Handler(thread.looper)
    private var codec: MediaCodec? = null
    private var started = false
    private var closed = false
    private var ptsUs = 0L
    private val freeInputs = ArrayDeque<Int>()
    private val pending = ArrayDeque<Pair<ByteArray, Boolean>>()
    private var loggedNoCsd = false
    private var decodedFrames = 0L
    private var inputCallbacks = 0L
    private var queuedAus = 0L
    private var renderedOut = 0L
    private var loggedNoImage = false
    private var convertNs = 0L
    // 复用缓冲：避免每帧分配 ~11MB（1080p 30fps 约 330MB/s GC 压力）
    private var yArr = ByteArray(0)
    private var uArr = ByteArray(0)
    private var vArr = ByteArray(0)
    private var outPixels = IntArray(0)
    private val yuvPool = Executors.newFixedThreadPool(4) { r ->
        Thread(r, "lrc-yuv").apply { isDaemon = true }
    }

    fun feed(data: ByteArray, key: Boolean): Boolean {
        if (closed) return false
        if (!started) {
            val csd = extractCsd(data)
            if (csd == null) {
                if (!loggedNoCsd) {
                    loggedNoCsd = true
                    Log.w("lrc", "H.264 首帧没有 SPS/PPS，丢弃等待关键帧")
                }
                return false
            }
            start(csd)
            if (!started) return false
        }
        synchronized(lock) {
            if (closed) return false
            pending.add(data to key)
            while (pending.size > 8) pending.removeFirst()
            drainLocked()
        }
        return true
    }

    /** 必须在**不持 [lock]** 时调用：start() 期间回调线程需要拿 [lock]。 */
    private fun start(csd: ByteArray) {
        synchronized(startLock) {
            if (started || closed) return
            doStart(csd)
        }
    }

    private fun doStart(csd: ByteArray) {
        try {
            val caps = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height)
            fmt.setByteBuffer("csd-0", ByteBuffer.wrap(csd))
            fmt.setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible,
            )
            caps.setCallback(object : MediaCodec.Callback() {
                override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
                    synchronized(lock) {
                        inputCallbacks += 1
                        if (inputCallbacks % 30L == 0L) Log.i("lrc", "H.264 输入回调 " + inputCallbacks)
                        if (!closed) {
                            freeInputs.add(index)
                            drainLocked()
                        }
                    }
                }

                override fun onOutputBufferAvailable(mc: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                    renderedOut += 1
                    if (renderedOut % 30L == 0L) Log.i("lrc", "H.264 输出帧 " + renderedOut + " size=" + info.size)
                    try {
                        val img = mc.getOutputImage(index)
                        if (img != null) {
                            try {
                                if (!closed) {
                                    val t0 = System.nanoTime()
                                    onFrame(convert(img))
                                    convertNs += System.nanoTime() - t0
                                    decodedFrames += 1
                                    if (decodedFrames % 30L == 0L) {
                                        Log.i(
                                            "lrc",
                                            "H.264 解码帧 " + decodedFrames + "（" + img.width + "x" + img.height +
                                                "）转换 " + (convertNs / 30L / 1_000_000L) + "ms/帧",
                                        )
                                        convertNs = 0L
                                    }
                                }
                            } finally {
                                img.close()
                            }
                        } else if (!loggedNoImage) {
                            loggedNoImage = true
                            Log.w("lrc", "H.264 输出不是 Flexible YUV（getOutputImage=null），无法转换")
                        }
                    } catch (e: Exception) {
                        Log.w("lrc", "H.264 取输出图像失败: " + e)
                    } finally {
                        try { mc.releaseOutputBuffer(index, false) } catch (_: Exception) { }
                    }
                }

                override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
                    Log.e("lrc", "H.264 解码器错误: " + e.message)
                }

                override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {
                    Log.i("lrc", "H.264 输出格式: " + format)
                }
            }, handler)
            caps.configure(fmt, null, null, 0)
            caps.start()
            Log.i("lrc", "H.264 解码器 codec=" + caps.name)
            synchronized(lock) {
                codec = caps
                started = true
            }
            Log.i("lrc", "H.264 解码器启动 " + width + "x" + height)
        } catch (e: Exception) {
            Log.e("lrc", "H.264 解码器启动失败: " + e)
            started = false
        }
    }

    /** 调用方必须持有 [lock]。 */
    private fun drainLocked() {
        val c = codec ?: return
        while (started && pending.isNotEmpty() && freeInputs.isNotEmpty()) {
            val idx = freeInputs.removeFirst()
            val job = pending.removeFirst()
            try {
                val ib = c.getInputBuffer(idx) ?: continue
                ib.clear()
                ib.put(job.first)
                val flags = if (job.second) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                c.queueInputBuffer(idx, 0, job.first.size, ptsUs, flags)
                queuedAus += 1
                if (queuedAus % 30L == 0L) Log.i("lrc", "H.264 送入 AU " + queuedAus + " size=" + job.first.size)
                ptsUs += 33_333L
            } catch (e: Exception) {
                Log.w("lrc", "H.264 送帧失败: " + e)
            }
        }
    }

    override fun close() {
        synchronized(lock) {
            if (closed) return
            closed = true
            pending.clear()
            freeInputs.clear()
        }
        try { codec?.stop() } catch (_: Exception) { }
        try { codec?.release() } catch (_: Exception) { }
        codec = null
        started = false
        yuvPool.shutdownNow()
        thread.quitSafely()
    }

    /** 从 Annex-B 字节流里拼 SPS(7)+PPS(8)（含起始码），作为 MediaCodec 的 csd-0。 */

    private fun extractCsd(data: ByteArray): ByteArray? {
        var sps: ByteArray? = null
        var pps: ByteArray? = null
        var i = 0
        while (i + 4 < data.size) {
            if (data[i].toInt() == 0 && data[i + 1].toInt() == 0 && data[i + 2].toInt() == 1) {
                val start = i
                val nalType = data[i + 3].toInt() and 0x1f
                var j = i + 4
                while (j + 3 < data.size && !(data[j].toInt() == 0 && data[j + 1].toInt() == 0 && data[j + 2].toInt() == 1)) {
                    j += 1
                }
                val end = if (j + 3 < data.size) j else data.size
                if (nalType == 7) sps = data.copyOfRange(start, end)
                if (nalType == 8) pps = data.copyOfRange(start, end)
                i = end
            } else {
                i += 1
            }
        }
        val s = sps ?: return null
        val p = pps ?: return null
        val out = ByteArray(s.size + p.size)
        System.arraycopy(s, 0, out, 0, s.size)
        System.arraycopy(p, 0, out, s.size, p.size)
        return out
    }

    /** YUV_420_888 → ARGB IntArray（BT.709 有限范围）。 */

    private fun convert(img: Image): IntArray {
        val w = img.width
        val h = img.height
        val uvH = (h + 1) shr 1
        val yp = img.planes[0]
        val up = img.planes[1]
        val vp = img.planes[2]
        val ys = yp.rowStride
        val us = up.rowStride
        val vs = vp.rowStride
        val yPix = yp.pixelStride
        val uPix = up.pixelStride
        val vPix = vp.pixelStride
        if (yArr.size < ys * h) yArr = ByteArray(ys * h)
        if (uArr.size < us * uvH) uArr = ByteArray(us * uvH)
        if (vArr.size < vs * uvH) vArr = ByteArray(vs * uvH)
        copyPlaneInto(yp, h, ys, yArr)
        copyPlaneInto(up, uvH, us, uArr)
        copyPlaneInto(vp, uvH, vs, vArr)
        if (outPixels.size != w * h) outPixels = IntArray(w * h)
        val out = outPixels
        val lanes = 4
        val chunk = (h + lanes - 1) / lanes
        val latch = CountDownLatch(lanes)
        for (lane in 0 until lanes) {
            val y0 = lane * chunk
            val y1 = minOf(h, y0 + chunk)
            if (y0 >= y1) {
                latch.countDown()
                continue
            }
            yuvPool.execute {
                try {
                    convertRows(w, y0, y1, yArr, uArr, vArr, ys, us, vs, yPix, uPix, vPix, out)
                } catch (e: Exception) {
                    Log.w("lrc", "YUV 线程失败: " + e)
                } finally {
                    latch.countDown()
                }
            }
        }
        latch.await()
        return out
    }

    private fun copyPlaneInto(plane: Image.Plane, rows: Int, rowStride: Int, dst: ByteArray) {
        val buf = plane.buffer
        for (r in 0 until rows) {
            buf.position(r * rowStride)
            val n = minOf(rowStride, buf.remaining())
            if (n > 0) buf.get(dst, r * rowStride, n)
        }
    }

    private fun convertRows(
        w: Int,
        y0: Int,
        y1: Int,
        yArr: ByteArray,
        uArr: ByteArray,
        vArr: ByteArray,
        ys: Int,
        us: Int,
        vs: Int,
        yPix: Int,
        uPix: Int,
        vPix: Int,
        out: IntArray,
    ) {
        var o = y0 * w
        for (y in y0 until y1) {
            val yRow = y * ys
            val uvRow = (y shr 1)
            val uRow = uvRow * us
            val vRow = uvRow * vs
            var x = 0
            while (x < w) {
                val yy = (yArr[yRow + x * yPix].toInt() and 0xff) - 16
                val c = x shr 1
                val u = (uArr[uRow + c * uPix].toInt() and 0xff) - 128
                val v = (vArr[vRow + c * vPix].toInt() and 0xff) - 128
                val base = 298 * yy
                val r = clamp((base + 459 * v) shr 8)
                val g = clamp((base - 55 * u - 136 * v) shr 8)
                val b = clamp((base + 541 * u) shr 8)
                out[o] = (0xff shl 24) or (r shl 16) or (g shl 8) or b
                o += 1
                x += 1
            }
        }
    }

    private fun clamp(v: Int): Int = if (v < 0) 0 else if (v > 255) 255 else v
}
