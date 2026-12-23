package com.example.lrcdesktop.p3c9f2a17.speech

/** 每次启动创建独立引擎。所有方法和事件都在主线程执行。 */
internal interface SpeechEngine : AutoCloseable {
    interface Listener {
        fun ready()
        fun result(text: String, final: Boolean)
        fun error(message: String)
    }

    fun start(listener: Listener)
    fun stop()
}

/** 录音开始前可以换引擎；开始后绝不自动重录，也不把中间结果当作最终文本。 */
internal class SpeechSession(
    private val pico: (() -> SpeechEngine)?,
    private val system: () -> SpeechEngine,
    private val schedule: (Long, Runnable) -> Unit,
    private val unschedule: (Runnable) -> Unit,
    private val onReady: () -> Unit,
    private val onPartial: (String) -> Unit,
    private val onFinal: (String) -> Unit,
    private val onError: (String) -> Unit,
    private val finalTimeoutMs: Long = 5_000L,
) : AutoCloseable {
    private var current: Attempt? = null
    private var closed = false

    fun start() {
        if (!closed && current == null) Attempt(pico != null).begin()
    }

    fun stop() = current?.stop() ?: Unit

    fun cancel() {
        val attempt = current ?: return
        current = null // 在释放前使回调失效，防止 cancel/destroy 触发同步回调。
        unschedule(attempt.timer)
        attempt.engine?.let { runCatching { it.close() } }
    }

    override fun close() {
        closed = true
        cancel()
    }

    private inner class Attempt(val usePico: Boolean) : SpeechEngine.Listener {
        var engine: SpeechEngine? = null
        private var listening = false
        private var stopping = false
        private var preview = ""
        val timer = Runnable {
            if (current === this) {
                when {
                    stopping -> error("等待识别结果超时")
                    listening -> stop()
                    else -> error("语音服务启动超时")
                }
            }
        }

        fun begin() {
            current = this
            schedule(8_000, timer)
            runCatching {
                engine = if (usePico) requireNotNull(pico).invoke() else system()
                engine!!.start(this)
            }.onFailure { error("语音服务不可用") }
        }

        override fun ready() {
            if (current !== this || listening || stopping) return
            listening = true
            unschedule(timer)
            schedule(60_000, timer)
            onReady()
        }

        fun stop() {
            if (stopping) return
            stopping = true
            if (!listening) return error("语音服务尚未就绪")
            unschedule(timer)
            schedule(finalTimeoutMs, timer)
            runCatching { engine?.stop() }.onFailure { error("停止录音失败") }
        }

        override fun result(text: String, final: Boolean) {
            if (current !== this) return
            if (final) {
                if (text.isBlank()) return error("没有听清，请再试一次")
                cancel()
                onFinal(text)
            } else if (text.isNotBlank() && text != preview) {
                ready()
                if (current !== this) return
                preview = text
                onPartial(text)
            }
        }

        override fun error(message: String) {
            if (current !== this) return
            cancel()
            if (usePico && !listening && !stopping) {
                Attempt(false).begin()
            } else {
                onError("$message。也可点文本框使用系统键盘听写")
            }
        }
    }
}
