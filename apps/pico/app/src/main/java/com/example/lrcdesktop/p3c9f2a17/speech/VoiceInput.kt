package com.example.lrcdesktop.p3c9f2a17.speech

import android.Manifest
import android.app.Activity
import android.app.Application
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer

internal class PcVoiceConfig(val endpoint: String, val token: String)

/** 只把本轮识别文本交给本地草稿，录音权限由界面在用户主动操作后申请。 */
internal class VoiceInput(
    activity: Activity,
    onPartial: (String) -> Unit,
    onFinal: (String) -> Unit,
    private val onError: (String) -> Unit,
    pc: PcVoiceConfig? = null,
) : AutoCloseable {
    var onReady: () -> Unit = {}

    private val app = activity.application
    private val main = Handler(Looper.getMainLooper())
    private val session = SpeechSession(
        pico = if (pc == null && PicoSpeech.configured(app)) ({ PicoSpeech(app) }) else null,
        system = { if (pc == null) AndroidSpeech(app) else PcSpeech(pc.endpoint, pc.token) },
        finalTimeoutMs = if (pc == null) 5_000L else 90_000L,
        schedule = { delay, timer -> main.postDelayed(timer, delay) },
        unschedule = { main.removeCallbacks(it) },
        onReady = { onReady() },
        onPartial = onPartial,
        onFinal = onFinal,
        onError = onError,
    )

    private fun onMain(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) block() else main.post(block)
    }

    fun start() = onMain {
        if (app.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            session.start()
        } else {
            onError("需要麦克风权限，也可点文本框使用系统键盘听写")
        }
    }

    fun stop() = onMain { session.stop() }
    fun cancel() = onMain { session.cancel() }
    override fun close() = onMain { session.close() }
}

private class AndroidSpeech(private val app: Application) : SpeechEngine, RecognitionListener {
    private var recognizer: SpeechRecognizer? = null
    private lateinit var listener: SpeechEngine.Listener

    override fun start(listener: SpeechEngine.Listener) {
        this.listener = listener
        if (!SpeechRecognizer.isRecognitionAvailable(app)) return listener.error("未找到系统语音服务")
        val service = SpeechRecognizer.createSpeechRecognizer(app)
        recognizer = service
        service.setRecognitionListener(this)
        service.startListening(Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
            putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
            putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1)
        })
    }

    override fun stop() {
        recognizer?.stopListening()
    }

    override fun close() {
        val service = recognizer ?: return
        recognizer = null
        try {
            service.cancel()
        } finally {
            service.destroy()
        }
    }

    private fun best(results: Bundle?) =
        results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull().orEmpty()

    override fun onReadyForSpeech(params: Bundle?) = listener.ready()
    override fun onBeginningOfSpeech() = listener.ready()
    override fun onPartialResults(results: Bundle?) = listener.result(best(results), false)
    override fun onResults(results: Bundle?) = listener.result(best(results), true)
    override fun onError(error: Int) = listener.error(when (error) {
        SpeechRecognizer.ERROR_SPEECH_TIMEOUT, SpeechRecognizer.ERROR_NO_MATCH -> "没有听清，请再试一次"
        SpeechRecognizer.ERROR_RECOGNIZER_BUSY, SpeechRecognizer.ERROR_AUDIO -> "麦克风被占用或录音失败"
        SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> "需要麦克风权限"
        SpeechRecognizer.ERROR_NETWORK, SpeechRecognizer.ERROR_NETWORK_TIMEOUT -> "语音服务网络异常"
        SpeechRecognizer.ERROR_LANGUAGE_NOT_SUPPORTED, SpeechRecognizer.ERROR_LANGUAGE_UNAVAILABLE ->
            "系统语音服务暂不支持当前语言"
        else -> "系统语音识别失败（$error）"
    })
    override fun onRmsChanged(rmsdB: Float) {}
    override fun onBufferReceived(buffer: ByteArray?) {}
    override fun onEndOfSpeech() {}
    override fun onEvent(eventType: Int, params: Bundle?) {}
}
