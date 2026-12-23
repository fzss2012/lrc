package com.example.lrcdesktop.p3c9f2a17.speech

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SpeechSessionTest {
    private class Engine : SpeechEngine {
        lateinit var events: SpeechEngine.Listener
        var stops = 0
        var closes = 0
        override fun start(listener: SpeechEngine.Listener) { events = listener }
        override fun stop() { stops++ }
        override fun close() {
            closes++
            events.error("释放引擎时的同步回调")
        }
    }

    private val pico = mutableListOf<Engine>()
    private val system = mutableListOf<Engine>()
    private val output = mutableListOf<String>()
    private val timers = mutableMapOf<Runnable, Long>()
    private val session = SpeechSession(
        pico = { Engine().also { pico.add(it) } },
        system = { Engine().also { system.add(it) } },
        schedule = { delay, task -> timers[task] = delay },
        unschedule = { timers.remove(it) },
        onReady = { output.add("就绪") },
        onPartial = { output.add("预览 $it") },
        onFinal = { output.add("结果 $it") },
        onError = { output.add("错误 $it") },
    )

    private fun expire(expectedDelay: Long) {
        assertEquals(expectedDelay, timers.values.single())
        timers.keys.single().run()
    }

    @Test fun oneFinalAfterStopAndNoDuplicatePreview() {
        session.start()
        session.start()
        val engine = pico.single()
        with(engine.events) {
            ready()
            ready()
            result("语音", false)
            result("语音", false)
            result("语音输入", false)
            session.stop()
            session.stop()
            result("语音输入。", true)
            result("语音输入。", true)
            error("迟到错误")
        }
        assertEquals(listOf("就绪", "预览 语音", "预览 语音输入", "结果 语音输入。"), output)
        assertTrue(timers.isEmpty())
        assertEquals(1, engine.stops)
        assertEquals(1, engine.closes)
    }

    @Test fun initializationTimeoutFallsBackAndRejectsStaleEvents() {
        session.start()
        val old = pico.single().events
        expire(8_000)
        old.ready()
        old.result("迟到", true)
        val current = system.single().events
        current.ready()
        current.result("新的文本", true)
        assertEquals(listOf("就绪", "结果 新的文本"), output)
        assertTrue(timers.isEmpty())
    }

    @Test fun failureAfterReadyDoesNotRestartMicrophone() {
        session.start()
        val events = pico.single().events
        events.ready()
        events.error("未听清")
        assertTrue(output.last().contains("未听清"))
        assertTrue(system.isEmpty())
        assertTrue(timers.isEmpty())
    }

    @Test fun finalTimeoutDoesNotTurnPreviewIntoConfirmedText() {
        session.start()
        val engine = pico.single()
        engine.events.ready()
        engine.events.result("未确认", false)
        expire(60_000)
        assertEquals(1, engine.stops)
        expire(5_000)
        engine.events.result("已超时", true)
        assertTrue(output.last().startsWith("错误"))
        assertTrue(output.none { it.startsWith("结果") })
        assertTrue(timers.isEmpty())
    }

    @Test fun cancelledCallbacksCannotAffectNewRecordingAndCloseIsPermanent() {
        session.start()
        val old = pico.single().events
        val staleTimer = timers.keys.single()
        session.cancel()
        session.start()
        old.result("不要", true)
        staleTimer.run()
        val current = pico.last().events
        current.ready()
        session.close()
        current.result("太迟", true)
        session.start()
        assertEquals(listOf("就绪"), output)
        assertEquals(2, pico.size)
        assertTrue(timers.isEmpty())
    }

    @Test fun stopWhileStartingCannotOpenAnotherMicrophone() {
        session.start()
        session.stop()
        pico.single().events.ready()
        assertTrue(output.single().startsWith("错误"))
        assertTrue(timers.isEmpty())
        assertTrue(system.isEmpty())
    }
}
