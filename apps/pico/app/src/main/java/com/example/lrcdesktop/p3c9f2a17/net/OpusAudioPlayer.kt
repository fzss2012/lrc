package com.example.lrcdesktop.p3c9f2a17.net

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import java.nio.ByteBuffer
import java.util.ArrayDeque
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * Ogg-Opus → AudioTrack（Phase 1 主线 A 音频半）。
 *
 * 被控端发来的 AudioFrame.data 是 **Ogg 页**（ffmpeg ogg muxer，每 20ms 一页；前几页含
 * OpusHead/OpusTags），不是裸 Opus 包。所以要：拆 Ogg 页 → 提取 OpusHead 作 csd-0；
 * 音频页取载荷喂 MediaCodec；PCM 进抖动队列后用 AudioTrack 播。
 */
class OpusAudioPlayer(
    private val sampleRate: Int = 48_000,
    private val channels: Int = 2,
) : AutoCloseable {
    private val lock = Any()
    private val thread = HandlerThread("lrc-opus").apply { start() }
    private val handler = Handler(thread.looper)
    private var codec: MediaCodec? = null
    private var track: AudioTrack? = null
    private var started = false
    private var closed = false
    private var csd: ByteArray? = null
    private var tags: ByteArray? = null
    private var ptsUs = 0L
    private val freeInputs = ArrayDeque<Int>()
    private val pending = ArrayDeque<ByteArray>()
    private val pcm = LinkedBlockingQueue<ByteArray>()
    private var writer: Thread? = null
    @Volatile private var writing = false
    private var decoded = 0L
    private var written = 0L
    private var dropped = 0L
    private var pcmFloat = false
    private var pages = 0L
    private var sawHead = false
    private var sawTags = false
    private var rereadErrors = 0
    private var audioPages = 0L
    private var audioPackets = 0L
    private var inputCalls = 0L
    private var renderedCalls = 0L

    /** 输入是一段可能包含多个 Ogg 页的字节流。 */
    fun feed(data: ByteArray) {
        if (closed) return
        var off = 0
        while (off + 27 <= data.size) {
            if (!(data[off] == 'O'.code.toByte() && data[off + 1] == 'g'.code.toByte() &&
                    data[off + 2] == 'g'.code.toByte() && data[off + 3] == 'S'.code.toByte())
            ) {
                // 主机若某天改成裸 Opus，这里兜底当单包
                if (!started) startDecoder()
                feedPacket(data.copyOfRange(off, data.size))
                return
            }
            val nsegs = data[off + 26].toInt() and 0xff
            if (off + 27 + nsegs > data.size) return
            var payloadSize = 0
            for (i in 0 until nsegs) payloadSize += data[off + 27 + i].toInt() and 0xff
            val payloadStart = off + 27 + nsegs
            val payloadEnd = payloadStart + payloadSize
            if (payloadEnd > data.size) return
            pages += 1
            val payload = data.copyOfRange(payloadStart, payloadEnd)
            when {
                startsWith(payload, "OpusHead") -> {
                    csd = payload
                    sawHead = true
                    Log.i("lrc", "音频：收到 OpusHead（" + payload.size + "B）hex=" + hexAll(payload))
                }
                startsWith(payload, "OpusTags") -> {
                    tags = payload
                    if (!sawTags) {
                        sawTags = true
                        Log.i("lrc", "音频：收到 OpusTags（" + payload.size + "B）")
                    }
                }
                else -> feedPackets(payload, nsegs, data, off + 27)
            }
            off = payloadEnd
        }
    }

    /** 一个 Ogg 页的载荷可能含多个 packet（按 lacing 段长度 255 续接）；这里按单页一包处理。 */
    private fun feedPackets(payload: ByteArray, nsegs: Int, page: ByteArray, segTable: Int) {
        audioPages += 1
        if (audioPages == 1L) {
            Log.i("lrc", "首个音频页载荷前 8B=" + hex(payload))
        }
        if (audioPages % 50L == 0L) Log.i("lrc", "音频页 " + audioPages + "（载荷 " + payload.size + "B）")
        var start = 0
        var cursor = 0
        for (i in 0 until nsegs) {
            val seg = page[segTable + i].toInt() and 0xff
            cursor += seg
            if (seg < 255) {
                if (cursor > start) feedPacket(payload.copyOfRange(start, cursor))
                start = cursor
            }
        }
        if (start < payload.size) feedPacket(payload.copyOfRange(start, payload.size))
    }

    private fun feedPacket(packet: ByteArray) {
        if (closed || packet.isEmpty()) return
        audioPackets += 1
        if (audioPackets % 50L == 0L) Log.i("lrc", "Opus 包 " + audioPackets + "（" + packet.size + "B）")
        if (!started) {
            if (csd == null) {
                // 没等到 OpusHead：伪造一个标准 48k/2ch 头（部分实现可接受）
                csd = fakeHead()
            }
            startDecoder()
            if (!started) return
        }
        synchronized(lock) {
            if (closed) return
            pending.add(packet)
            while (pending.size > 8) pending.removeFirst()
            drainLocked()
        }
    }

    private val startLock = Any()

    /** 注意：不持 [lock] 调 MediaCodec.start()（回调线程要拿 lock，持锁会死锁）。 */
    private fun startDecoder() {
        synchronized(startLock) {
            if (started || closed) return
            doStartDecoder()
        }
        if (started && writer == null) {
            writing = true
            writer = Thread({ writerLoop() }, "lrc-audio-writer").apply {
                isDaemon = true
                start()
            }
        }
    }

    private fun doStartDecoder() {
        synchronized(lock) {
            if (started || closed) return
            var c: MediaCodec? = null
            try {
                val fmt = MediaFormat.createAudioFormat("audio/opus", sampleRate, channels)
                val head = csd
                if (head != null) fmt.setByteBuffer("csd-0", ByteBuffer.wrap(head))
                val tag = tags
                if (tag != null) fmt.setByteBuffer("csd-1", ByteBuffer.wrap(tag))
                c = try {
                    // 先试 OMX 软解（部分 PICO 固件上 c2 版不出 PCM）
                    MediaCodec.createByCodecName("OMX.google.opus.decoder")
                } catch (e: Exception) {
                    MediaCodec.createDecoderByType("audio/opus")
                }
                c.setCallback(object : MediaCodec.Callback() {
                    override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
                        synchronized(lock) {
                            inputCalls += 1
                            if (inputCalls % 50L == 0L) Log.i("lrc", "Opus 输入回调 " + inputCalls)
                            if (!closed) {
                                freeInputs.add(index)
                                drainLocked()
                            }
                        }
                    }

                    override fun onOutputBufferAvailable(mc: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                        renderedCalls += 1
                        if (renderedCalls <= 3) Log.i("lrc", "Opus 输出回调 size=" + info.size + " flags=" + info.flags)
                        try {
                            if (!closed && info.size > 0) {
                                val buf = mc.getOutputBuffer(index)
                                if (buf != null) {
                                    buf.position(info.offset)
                                    buf.limit(info.offset + info.size)
                                    val out = ByteArray(info.size)
                                    buf.get(out)
                                    decoded += 1
                                    enqueuePcm(out)
                                }
                            }
                        } catch (e: Exception) {
                            Log.w("lrc", "Opus 输出读取失败: " + e)
                        } finally {
                            try { mc.releaseOutputBuffer(index, false) } catch (_: Exception) { }
                        }
                    }

                    override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
                        Log.e("lrc", "Opus 解码器错误: code=" + e.errorCode + " msg=" + e.message + " diag=" + e.diagnosticInfo)
                        synchronized(lock) {
                            started = false
                            try { mc.release() } catch (_: Exception) { }
                            if (codec === mc) codec = null
                        }
                    }

                    override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {
                        Log.i("lrc", "Opus 输出格式: " + format)
                        val enc = if (format.containsKey(MediaFormat.KEY_PCM_ENCODING)) {
                            format.getInteger(MediaFormat.KEY_PCM_ENCODING)
                        } else {
                            AudioFormat.ENCODING_PCM_16BIT
                        }
                        pcmFloat = enc == AudioFormat.ENCODING_PCM_FLOAT
                        ensureTrack()
                    }
                }, handler)
                c.configure(fmt, null, null, 0)
                c.start()
                codec = c
                started = true
                Log.i("lrc", "Opus 解码器 codec=" + c.name + (if (head != null) " csd=" + head.size + "B" else " 无csd"))
            } catch (e: Exception) {
                Log.e("lrc", "Opus 解码器启动失败: " + e)
                try { c?.release() } catch (_: Exception) { }
                started = false
            }
        }
    }

    private fun drainLocked() {
        val c = codec ?: return
        while (started && pending.isNotEmpty() && freeInputs.isNotEmpty()) {
            val idx = freeInputs.removeFirst()
            val packet = pending.removeFirst()
            try {
                val ib = c.getInputBuffer(idx) ?: continue
                ib.clear()
                ib.put(packet)
                c.queueInputBuffer(idx, 0, packet.size, ptsUs, 0)
                ptsUs += 20_000L
            } catch (e: Exception) {
                rereadErrors += 1
                if (rereadErrors <= 3) Log.w("lrc", "Opus 送包失败: " + e)
            }
        }
    }

    private fun ensureTrack() {
        if (track != null) return
        val channelMask = if (channels > 1) AudioFormat.CHANNEL_OUT_STEREO else AudioFormat.CHANNEL_OUT_MONO
        val encoding = if (pcmFloat) AudioFormat.ENCODING_PCM_FLOAT else AudioFormat.ENCODING_PCM_16BIT
        val min = AudioTrack.getMinBufferSize(sampleRate, channelMask, encoding)
        val buffer = maxOf(min, sampleRate * channels * (if (pcmFloat) 4 else 2) / 5) // ~200ms
        try {
            val t = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build(),
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setSampleRate(sampleRate)
                        .setChannelMask(channelMask)
                        .setEncoding(encoding)
                        .build(),
                )
                .setBufferSizeInBytes(buffer)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .build()
            t.play()
            track = t
            Log.i("lrc", "AudioTrack 启动 " + sampleRate + "Hz/" + channels + "ch buf=" + buffer)
        } catch (e: Exception) {
            Log.e("lrc", "AudioTrack 启动失败: " + e)
        }
    }

    private fun enqueuePcm(data: ByteArray) {
        if (pcmFloat) pcm.add(floatToS16(data))
        else pcm.add(data)
        while (pcm.size > 25) {
            pcm.poll()
            dropped += 1
            if (dropped % 50L == 1L) Log.w("lrc", "音频积压，丢弃旧帧 dropped=" + dropped)
        }
    }

    private fun writerLoop() {
        val pre = ArrayList<ByteArray>(3)
        while (writing && pre.size < 3) {
            val b = pcm.poll(200, TimeUnit.MILLISECONDS) ?: break
            pre.add(b)
        }
        for (b in pre) writeChunk(b)
        while (writing) {
            val b = try { pcm.poll(200, TimeUnit.MILLISECONDS) } catch (_: InterruptedException) { null } ?: continue
            writeChunk(b)
        }
    }

    private fun writeChunk(data: ByteArray) {
        if (track == null) ensureTrack()
        val tt = track ?: return
        try {
            val n = tt.write(data, 0, data.size)
            if (n > 0) {
                written += n
                if (decoded % 50L == 0L && decoded > 0) {
                    Log.i("lrc", "音频：解码 " + decoded + " 包，写入 " + written + "B，页=" + pages)
                }
            }
        } catch (e: Exception) {
            Log.w("lrc", "AudioTrack 写入失败: " + e)
        }
    }

    private fun floatToS16(data: ByteArray): ByteArray {
        val fb = ByteBuffer.wrap(data).order(java.nio.ByteOrder.LITTLE_ENDIAN)
        val out = ByteArray(data.size / 2)
        var o = 0
        while (fb.remaining() >= 4) {
            val f = fb.float
            val s = (f.coerceIn(-1f, 1f) * 32767f).toInt()
            out[o] = (s and 0xff).toByte()
            out[o + 1] = ((s shr 8) and 0xff).toByte()
            o += 2
        }
        return out
    }

    private fun hexAll(data: ByteArray): String {
        val sb = StringBuilder()
        for (b in data) sb.append(String.format("%02x", b.toInt() and 0xff))
        return sb.toString()
    }

    private fun hex(data: ByteArray): String {
        val n = minOf(8, data.size)
        val sb = StringBuilder()
        for (i in 0 until n) sb.append(String.format("%02x", data[i].toInt() and 0xff))
        return sb.toString()
    }

    private fun startsWith(data: ByteArray, prefix: String): Boolean {
        if (data.size < prefix.length) return false
        for (i in prefix.indices) {
            if (data[i] != prefix[i].code.toByte()) return false
        }
        return true
    }

    private fun fakeHead(): ByteArray {
        val b = ByteArray(19)
        System.arraycopy("OpusHead".toByteArray(Charsets.US_ASCII), 0, b, 0, 8)
        b[8] = 1
        b[9] = channels.toByte()
        b[10] = 0x38.toByte()
        b[11] = 0x01
        b[12] = (sampleRate and 0xff).toByte()
        b[13] = ((sampleRate shr 8) and 0xff).toByte()
        b[14] = (sampleRate shr 16 and 0xff).toByte()
        b[15] = (sampleRate shr 24 and 0xff).toByte()
        b[16] = 0
        b[17] = 0
        b[18] = 0
        return b
    }

    override fun close() {
        synchronized(lock) {
            if (closed) return
            closed = true
            pending.clear()
            freeInputs.clear()
        }
        writing = false
        writer?.interrupt()
        pcm.clear()
        try { codec?.stop() } catch (_: Exception) { }
        try { codec?.release() } catch (_: Exception) { }
        try { track?.stop() } catch (_: Exception) { }
        try { track?.release() } catch (_: Exception) { }
        codec = null
        track = null
        started = false
        thread.quitSafely()
    }
}
