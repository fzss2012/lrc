package com.example.lrcdesktop.p3c9f2a17.speech

import android.app.Application
import android.content.pm.PackageManager
import com.pico.pps.sdk.speech.ISpeechClient
import com.pico.pps.sdk.speech.PicoSpeechClient
import com.pico.pps.sdk.speech.listener.SpeechListener
import com.pico.pps.sdk.speech.model.SpeechAsrError
import com.pico.pps.sdk.speech.model.SpeechAsrResult

/** PPS 1.0.0 的回调是进程全局的，需在关闭时解绑，并忽略上一轮的延迟消息。 */
internal class PicoSpeech(private val app: Application) : SpeechEngine, SpeechListener {
    companion object {
        private var owner: PicoSpeech? = null
        private val recentIds = ArrayDeque<String>()

        fun configured(app: Application): Boolean = runCatching {
            val flags = PackageManager.ApplicationInfoFlags.of(PackageManager.GET_META_DATA.toLong())
            val info = app.packageManager.getApplicationInfo(app.packageName, flags)
            !info.metaData?.getString("pvr.app.id").isNullOrBlank() &&
                app.packageManager.getApplicationInfo("com.bytedance.pico.matrix", flags).enabled
        }.getOrDefault(false)
    }

    private lateinit var listener: SpeechEngine.Listener
    private lateinit var client: ISpeechClient
    private var initialized = false
    private var recording = false
    private var sessionId: String? = null

    override fun start(listener: SpeechEngine.Listener) {
        check(owner == null)
        this.listener = listener
        // 官方 AAR 中工厂名为 getSportClient，构造时 BaseClient 自动初始化 PPSSdkCore。
        client = PicoSpeechClient.getSportClient(app)
        owner = this
        client.setAsrResultCallback(this)
        client.initAsrEngine(app)
    }

    override fun onSpeechInitResult(code: Int, message: String?) {
        app.mainExecutor.execute {
            if (owner !== this || initialized) return@execute
            if (code != 0) return@execute listener.error("PICO 语音初始化失败（$code）")
            initialized = true
            val result = runCatching { client.startAsr(true, 60, true) }.getOrDefault(-1)
            if (result != 0) return@execute listener.error("PICO 录音启动失败（$result）")
            recording = true
            listener.ready()
        }
    }

    private fun accepts(id: String?): Boolean {
        if (owner !== this || !initialized || id.isNullOrBlank() || id in recentIds) return false
        if (sessionId == null) sessionId = id
        return sessionId == id
    }

    override fun onSpeechMessage(result: SpeechAsrResult) {
        app.mainExecutor.execute {
            if (accepts(result.sessionId)) listener.result(result.text.orEmpty(), result.getFinal() == true)
        }
    }

    override fun onSpeechError(error: SpeechAsrError) {
        app.mainExecutor.execute {
            if (!accepts(error.sessionId)) return@execute
            listener.error(when (error.code) {
                -402, -700 -> "麦克风被占用或录音失败"
                1013, 1014 -> "没有听清，请再试一次"
                -1100, -1101 -> "PICO 语音认证失败"
                else -> "PICO 语音识别失败（${error.code}）"
            })
        }
    }

    override fun stop() {
        if (recording) {
            check(client.stopAsr() == 0)
            recording = false
        }
    }

    override fun close() {
        if (owner !== this) return
        owner = null
        sessionId?.let {
            recentIds.addLast(it)
            if (recentIds.size > 8) recentIds.removeFirst()
        }
        runCatching { client.setAsrResultCallback(null) }
        runCatching { stop() }
        runCatching { client.unInitAsrEngine() }
    }
}
