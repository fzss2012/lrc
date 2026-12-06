package com.example.lrcdesktop.p3c9f2a17.net

import java.util.concurrent.ConcurrentHashMap

/**
 * 同步 dispatcher：单测里直接把回调跑在当前线程，不需要 Android Looper（规范 §10.2）。
 * [postDelayed] 用后台线程模拟延迟，并支持 [remove] 取消（能力探测 1 秒超时用得到）。
 */
class DirectDispatcher : SessionDispatcher {
    private val cancelled = ConcurrentHashMap<Runnable, Boolean>()

    override fun post(runnable: Runnable) {
        if (cancelled.containsKey(runnable)) return
        runnable.run()
    }

    override fun postDelayed(delayMs: Long, runnable: Runnable) {
        Thread {
            try {
                Thread.sleep(delayMs)
            } catch (_: InterruptedException) {
                return@Thread
            }
            if (!cancelled.containsKey(runnable)) runnable.run()
        }.apply { isDaemon = true }.start()
    }

    override fun remove(runnable: Runnable) {
        cancelled[runnable] = true
    }
}

/** 小工具：轮询等待条件成立。 */
fun awaitTrue(timeoutMs: Long, stepMs: Long = 20, cond: () -> Boolean): Boolean {
    val until = System.currentTimeMillis() + timeoutMs
    while (System.currentTimeMillis() < until) {
        if (cond()) return true
        Thread.sleep(stepMs)
    }
    return cond()
}

/** 读满 n 字节或抛异常（测试用）。 */
fun java.io.InputStream.readExactly(n: Int): ByteArray {
    val out = ByteArray(n)
    var off = 0
    while (off < n) {
        val r = read(out, off, n - off)
        if (r < 0) throw java.io.EOFException("流提前结束")
        off += r
    }
    return out
}
