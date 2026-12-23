package com.example.lrcdesktop.p3c9f2a17.speech

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import java.io.IOException
import java.io.InterruptedIOException
import java.net.URI
import java.net.URL
import java.nio.ByteBuffer
import java.nio.ByteOrder
import javax.net.ssl.HttpsURLConnection
import kotlin.concurrent.thread
import org.json.JSONObject

/** 仅供用户显式选择的自部署识别服务。录音只保存在内存中，停止后才发送。 */
internal class PcSpeech(val endpoint: String, val token: String) : SpeechEngine {
    private val main = Handler(Looper.getMainLooper())
    private var worker: Thread? = null
    @Volatile private var stopped = false
    @Volatile private var cancelled = false
    @Volatile private var connection: HttpsURLConnection? = null

    override fun start(listener: SpeechEngine.Listener) {
        check(worker == null && !cancelled)
        val url = validatedUrl(endpoint, token)
            ?: return listener.error("请输入完整的 HTTPS 识别地址和有效的访问令牌")
        worker = thread(name = "lrc-pc-speech") {
            val audio = try {
                record { main.post { if (!cancelled) listener.ready() } }
            } catch (_: Exception) {
                main.post { if (!cancelled) listener.error("麦克风无法录音，请检查权限或占用情况") }
                return@thread
            }
            try {
                if (cancelled) return@thread
                if (audio.isEmpty()) {
                    main.post { if (!cancelled) listener.error("未录到声音，请重试") }
                    return@thread
                }
                val request = url.openConnection() as HttpsURLConnection
                connection = request
                if (cancelled) return@thread
                val response = postAudio(request, token, audio) { cancelled }
                val text = JSONObject(response).opt("text") as? String
                main.post {
                    if (cancelled) return@post
                    if (text == null) listener.error("识别服务未返回文本")
                    else listener.result(text, true)
                }
            } catch (failure: HttpFailure) {
                main.post { if (!cancelled) listener.error("识别服务返回 HTTP ${failure.status}") }
            } catch (_: Exception) {
                main.post { if (!cancelled) listener.error("无法完成电脑识别，请检查网络、证书和服务地址") }
            } finally {
                audio.fill(0)
                runCatching { connection?.disconnect() }
                connection = null
            }
        }
    }

    // 权限由 VoiceInput 在启动引擎前检查。录制中被撤权也按录音失败处理。
    @SuppressLint("MissingPermission")
    private fun record(ready: () -> Unit): ByteArray {
        val channel = AudioFormat.CHANNEL_IN_MONO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val bufferSize = AudioRecord.getMinBufferSize(RATE, channel, encoding)
        check(bufferSize > 0)
        val recorder = AudioRecord.Builder()
            .setAudioSource(MediaRecorder.AudioSource.VOICE_RECOGNITION)
            .setAudioFormat(AudioFormat.Builder().setSampleRate(RATE)
                .setChannelMask(channel).setEncoding(encoding).build())
            .setBufferSizeInBytes(maxOf(bufferSize * 2, 6400))
            .build()
        val samples = ShortArray(MAX_SAMPLES)
        try {
            if (cancelled || stopped) return byteArrayOf()
            recorder.startRecording()
            check(recorder.recordingState == AudioRecord.RECORDSTATE_RECORDING)
            ready()
            val deadline = SystemClock.elapsedRealtime() + 60_000
            var count = 0
            while (!cancelled && !stopped && count < MAX_SAMPLES && SystemClock.elapsedRealtime() < deadline) {
                val size = recorder.read(samples, count, minOf(1600, MAX_SAMPLES - count), AudioRecord.READ_NON_BLOCKING)
                check(size >= 0)
                if (size == 0) Thread.sleep(10) else count += size
            }
            return if (cancelled || count == 0) byteArrayOf() else wav(samples, count)
        } finally {
            samples.fill(0)
            recorder.release()
        }
    }

    override fun stop() {
        stopped = true
    }

    override fun close() {
        if (cancelled) return
        cancelled = true
        worker?.interrupt()
        // 某些设备上 disconnect 会阻塞，不占用主线程。
        connection?.let { request ->
            thread(name = "lrc-pc-abort") { runCatching { request.disconnect() } }
        }
    }

    private class HttpFailure(val status: Int) : IOException()

    companion object {
        private const val RATE = 16_000
        private const val MAX_SAMPLES = RATE * 60

        fun validatedUrl(endpoint: String, token: String): URL? = runCatching {
            val uri = URI(endpoint)
            require(uri.scheme.equals("https", true) && !uri.host.isNullOrBlank())
            require(uri.rawUserInfo == null && uri.rawFragment == null)
            require(uri.port == -1 || uri.port in 1..65535)
            require(token.isNotEmpty() && token.all { it in '!'..'~' })
            uri.toURL()
        }.getOrNull()

        fun wav(samples: ShortArray, count: Int): ByteArray {
            require(count in 1..minOf(MAX_SAMPLES, samples.size))
            val bytes = count * 2
            val output = ByteBuffer.allocate(44 + bytes).order(ByteOrder.LITTLE_ENDIAN)
            output.put("RIFF".toByteArray()).putInt(36 + bytes)
            output.put("WAVEfmt ".toByteArray()).putInt(16)
            output.putShort(1).putShort(1).putInt(RATE).putInt(RATE * 2)
            output.putShort(2).putShort(16)
            output.put("data".toByteArray()).putInt(bytes)
            output.asShortBuffer().put(samples, 0, count)
            return output.array()
        }

        fun postAudio(
            request: HttpsURLConnection,
            token: String,
            audio: ByteArray,
            cancelled: () -> Boolean = { false },
        ): String {
            request.apply {
                instanceFollowRedirects = false
                useCaches = false
                connectTimeout = 5_000
                readTimeout = 75_000
                requestMethod = "POST"
                doOutput = true
                setRequestProperty("Authorization", "Bearer $token")
                setRequestProperty("Content-Type", "audio/wav")
                setRequestProperty("Accept", "application/json")
                setFixedLengthStreamingMode(audio.size)
            }
            if (cancelled()) throw InterruptedIOException()
            request.outputStream.use { stream ->
                // 建连与 TLS 握手期间也可能取消，停止后不再写入后续音频。
                for (offset in audio.indices step 16_384) {
                    if (cancelled()) throw InterruptedIOException()
                    stream.write(audio, offset, minOf(16_384, audio.size - offset))
                }
            }
            val status = request.responseCode
            if (status !in 200..299) throw HttpFailure(status)
            val body = request.inputStream.use { it.readNBytes(65_537) }
            if (body.size > 65_536) throw IOException("响应过大")
            return body.toString(Charsets.UTF_8)
        }
    }
}
