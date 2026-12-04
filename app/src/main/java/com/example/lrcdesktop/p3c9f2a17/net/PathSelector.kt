package com.example.lrcdesktop.p3c9f2a17.net

import android.content.Context
import android.util.Log

/**
 * 路径选择阶梯（P2P 传输层规范 §8）：direct_udp → relay_udp → tcp，带路径记忆与降级日志。
 */
class PathSelector(
    private val endpoint: Endpoint,
    private val memory: PathMemory = InMemoryPathMemory(),
) {
    data class Selected(val link: Link, val path: Path)

    /**
     * 按策略连接，返回已建立但**尚未握手**的链路。
     * 每个阶梯失败都记录并降级；全部失败抛 [LinkException]。
     */
    fun connect(progress: (String) -> Unit = {}): Selected {
        val errors = ArrayList<String>()
        val signal = endpoint.signalAddress()
        val policy = endpoint.policy

        // 0) 同网段优化：先 300 ms 探测用户填写的地址（规范 §8.4 对策 2），命中则跳过整个 P2P 阶梯
        if (policy == PathPolicy.AUTO && endpoint.preferLocalTcpProbe) {
            progress("探测局域网 TCP …")
            if (TcpLink.probe(endpoint.host, endpoint.port, LOCAL_PROBE_MS)) {
                progress("局域网 TCP 可达，使用 tcp")
                return tcp(progress)
            }
            Log.i("lrc", "本地 TCP 探测未命中，进入 P2P 阶梯")
        }

        if (signal == null || !policy.udpEnabled()) {
            return tcp(progress)
        }

        // preferred：上次成功的路径优先，但总要保留 TCP 兜底（规范 §8.2）
        val attempts = ArrayList<Attempt>()
        val udpAttempt = if (policy == PathPolicy.RELAY) Attempt.RELAY else Attempt.UDP
        if (memory.last() == Path.TCP) {
            attempts.add(Attempt.TCP)
            attempts.add(udpAttempt)
        } else {
            attempts.add(udpAttempt)
            attempts.add(Attempt.TCP)
        }
        // --path direct：只允许 direct_udp，失败即报错（规范 §8.1）
        if (policy == PathPolicy.DIRECT) {
            attempts.remove(Attempt.TCP)
        }

        for (attempt in attempts) {
            try {
                return when (attempt) {
                    Attempt.UDP -> udp(signal, progress, requireDirect = policy == PathPolicy.DIRECT)
                    Attempt.RELAY -> udp(signal, progress, forceRelay = true)
                    Attempt.TCP -> tcp(progress)
                }
            } catch (e: Exception) {
                val reason = e.message ?: e.javaClass.simpleName
                errors.add((if (attempt == Attempt.TCP) "tcp" else "udp") + ": " + reason)
                Log.w("lrc", "路径 " + attempt + " 不可用: " + reason)
                progress("路径 " + attempt + " 不可用：" + reason)
            }
        }
        throw LinkException("所有路径均不可用 —— " + errors.joinToString("; "))
    }

    private fun udp(signal: java.net.InetSocketAddress, progress: (String) -> Unit, requireDirect: Boolean = false, forceRelay: Boolean = false): Selected {
        progress(if (forceRelay) "连接 relay …" else "打洞连接 …")
        val punchMs = if (forceRelay) 0 else PUNCH_MS
        val established = RelayClient.connect(signal, endpoint.room, punchMs, allowRelay = !requireDirect)
        if (requireDirect && established.mode !is UdpMode.Direct) {
            try {
                established.channel.close()
            } catch (_: Exception) {
            }
            throw LinkException("--path direct 要求打洞成功，但已降级 relay")
        }
        val link = UdpLink(established.channel, established.connPeer(), established.mode)
        memory.save(link.path)
        progress("已建立 " + link.path.wireName)
        return Selected(link, link.path)
    }

    private fun tcp(progress: (String) -> Unit): Selected {
        progress("TCP 连接 " + endpoint.host + ":" + endpoint.port + " …")
        val link = TcpLink.connect(endpoint.host, endpoint.port, endpoint.connectTimeoutMs)
        memory.save(Path.TCP)
        return Selected(link, Path.TCP)
    }

    private enum class Attempt { UDP, RELAY, TCP }

    companion object {
        private const val LOCAL_PROBE_MS = 300
        private const val PUNCH_MS = 2000
    }
}

/** 路径记忆的 Android 实现：SharedPreferences 键 `lrc.path.last`（规范 §8.2）。 */
class PrefsPathMemory(context: Context, private val key: String = "lrc.path.last") : PathMemory {
    private val prefs = context.applicationContext.getSharedPreferences("lrc", Context.MODE_PRIVATE)

    override fun last(): Path? = Path.fromWire(prefs.getString(key, null))

    override fun save(path: Path) {
        prefs.edit().putString(key, path.wireName).apply()
    }
}
