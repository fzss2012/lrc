package com.example.lrcdesktop.p3c9f2a17.net

import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

/**
 * 账号与设备目录客户端，逐函数对齐 D:\lrc\crates\lrc-directory\src\lib.rs。
 *
 * 线格式：HTTPS POST {endpoint}/v1/{action}，body 为 a=b&c=d（RFC3986 百分号编码），
 * 响应是制表符分隔、逐字段百分号编码的文本行。**不是 JSON**，不要按 JSON 解析。
 */
class DirectoryException(
    val kind: Kind,
    message: String,
    cause: Throwable? = null,
) : IOException(message, cause) {
    enum class Kind { UNAUTHORIZED, UNAVAILABLE, REJECTED }
}

/** 登录成功后的会话凭据。 */
data class DirectoryLogin(val token: String, val room: Long)

/** 心跳里上报的本机状态（控制端 App 只填 allow/ready，其余留空）。 */
data class DirectoryReport(
    val allow: Boolean = false,
    val ready: Boolean = true,
    val tcp: String? = null,
    val tunnel: String? = null,
    val activeSession: String? = null,
    val activePath: String? = null,
)

enum class DeviceStatus(val wire: String) {
    AVAILABLE("available"),
    PREPARING("preparing"),
    DISABLED("disabled"),
    BUSY("busy"),
    OFFLINE("offline");

    companion object {
        fun parse(value: String): DeviceStatus =
            entries.firstOrNull { it.wire == value }
                ?: throw DirectoryException(DirectoryException.Kind.UNAVAILABLE, "未知设备状态: " + value)
    }
}

data class Device(
    val id: String,
    val name: String,
    val status: DeviceStatus,
    val lastSeen: Long,
    /** 房间号是 32 位无符号数（0..4294967295），必须用 Long 承载。 */
    val room: Long,
)

data class DirectorySession(
    val id: String,
    val controllerId: String,
    val targetId: String,
    val phase: String,
    val path: String,
)

/** 一次心跳返回的目录快照。 */
data class DirectorySnapshot(
    val updatedAt: Long = 0,
    val devices: List<Device> = emptyList(),
    val sessions: List<DirectorySession> = emptyList(),
)

/** 目录分配的连接授权：目标、信令、房间和本次会话专用密钥。 */
data class ConnectionGrant(
    val id: String,
    val secret: String,
    val controllerId: String,
    val targetId: String,
    val targetName: String,
    val signal: String,
    /** 32 位无符号房间号。 */
    val room: Long,
    val tcp: String?,
    val tunnel: String?,
    val ttlSecs: Long,
)

class DirectoryClient(private val endpoint: String = DEFAULT_ENDPOINT) {

    /** 登录并登记本机。deviceId 必须是 16 位十六进制，否则服务端返回 400。 */
    fun login(account: String, password: String, deviceId: String, name: String): DirectoryLogin {
        val reply = request(
            "login",
            listOf(
                "account" to account,
                "password" to password,
                "device_id" to deviceId,
                "name" to name,
            ),
        )
        val fields = row(reply.trimEnd('\n', '\r'))
        if (fields.size != 2) throw DirectoryException(UNAVAILABLE, "登录响应字段数量不符: " + fields.size)
        return DirectoryLogin(fields[0], numberU32(fields[1]))
    }

    fun heartbeat(token: String, report: DirectoryReport): DirectorySnapshot =
        decodeSnapshot(
            request(
                "heartbeat",
                listOf(
                    "token" to token,
                    "allow" to (if (report.allow) "1" else "0"),
                    "ready" to (if (report.ready) "1" else "0"),
                    "tcp" to (report.tcp ?: ""),
                    "tunnel" to (report.tunnel ?: ""),
                    "active_session" to (report.activeSession ?: ""),
                    "active_path" to (report.activePath ?: ""),
                ),
            ),
        )

    fun rename(token: String, name: String) {
        request("rename", listOf("token" to token, "name" to name))
    }

    /** 控制端申请连接目标设备，返回本次会话的授权。 */
    fun allocate(token: String, targetId: String): ConnectionGrant =
        decodeGrant(request("allocate", listOf("token" to token, "target" to targetId)))

    /** 被控端取入站授权（PICO 客户端只做控制端，保留以对齐协议）。 */
    fun incoming(token: String, sessionId: String): ConnectionGrant =
        decodeGrant(request("incoming", listOf("token" to token, "session" to sessionId)))

    fun active(token: String, sessionId: String, path: String) {
        request("active", listOf("token" to token, "session" to sessionId, "path" to path))
    }

    fun disconnected(token: String, sessionId: String) {
        request("disconnected", listOf("token" to token, "session" to sessionId))
    }

    fun end(token: String, sessionId: String) {
        request("end", listOf("token" to token, "session" to sessionId))
    }

    fun offline(token: String) {
        request("offline", listOf("token" to token))
    }

    fun logout(token: String) {
        request("logout", listOf("token" to token))
    }

    private fun request(action: String, fields: List<Pair<String, String>>): String {
        val body = fields.joinToString("&") { (k, v) -> k + "=" + escape(v) }.toByteArray(Charsets.UTF_8)
        val url = URL(endpoint + "/v1/" + action)
        val conn = url.openConnection() as HttpURLConnection
        try {
            conn.requestMethod = "POST"
            conn.doOutput = true
            conn.connectTimeout = TIMEOUT_MS
            conn.readTimeout = TIMEOUT_MS
            conn.setRequestProperty("Content-Type", "application/x-www-form-urlencoded")
            conn.setFixedLengthStreamingMode(body.size)
            conn.outputStream.use { it.write(body) }
            val status = conn.responseCode
            when (status) {
                HttpURLConnection.HTTP_OK -> return readBody(conn.inputStream)
                401 -> throw DirectoryException(UNAUTHORIZED, "账号或密码错误，或本机登录已失效")
                400, 403, 404, 409, 410 -> {
                    val text = readBodyOrEmpty(conn.errorStream)
                    throw DirectoryException(REJECTED, text.trim().ifEmpty { "请求被拒绝（HTTP " + status + "）" })
                }
                429 -> throw DirectoryException(UNAVAILABLE, "请求过于频繁（HTTP 429），请稍后再试")
                else -> throw DirectoryException(UNAVAILABLE, "暂时无法连接账号服务（HTTP " + status + "）")
            }
        } catch (e: DirectoryException) {
            throw e
        } catch (e: IOException) {
            throw DirectoryException(UNAVAILABLE, "暂时无法连接账号服务", e)
        } finally {
            conn.disconnect()
        }
    }

    private fun readBody(stream: java.io.InputStream?): String {
        if (stream == null) return ""
        stream.use { input ->
            val buf = ByteArray(8192)
            val out = java.io.ByteArrayOutputStream()
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                out.write(buf, 0, n)
                if (out.size() > MAX_BODY) throw DirectoryException(UNAVAILABLE, "账号服务响应过大")
            }
            return out.toString("UTF-8")
        }
    }

    private fun readBodyOrEmpty(stream: java.io.InputStream?): String =
        try { readBody(stream) } catch (e: IOException) { "" }

    companion object {
        const val DEFAULT_ENDPOINT = "https://118.24.79.47"
        const val DEFAULT_SIGNAL = "118.24.79.47:7801"
        private const val TIMEOUT_MS = 5000
        private const val MAX_BODY = 1 shl 20
        private val UNAUTHORIZED = DirectoryException.Kind.UNAUTHORIZED
        private val UNAVAILABLE = DirectoryException.Kind.UNAVAILABLE
        private val REJECTED = DirectoryException.Kind.REJECTED

        /** 逐字节对齐 Rust 的 escape()：仅保留 ASCII 字母数字和 -_.~ ，其余 %XX 大写。 */
        fun escape(value: String): String {
            val out = StringBuilder(value.length)
            for (b in value.toByteArray(Charsets.UTF_8)) {
                val c = b.toInt() and 0xFF
                val keep = (c in 0x30..0x39) || (c in 0x41..0x5A) || (c in 0x61..0x7A) ||
                    c == '-'.code || c == '_'.code || c == '.'.code || c == '~'.code
                if (keep) {
                    out.append(c.toChar())
                } else {
                    out.append('%')
                    out.append(HEX[(c shr 4) and 0xF])
                    out.append(HEX[c and 0xF])
                }
            }
            return out.toString()
        }

        fun unescape(value: String): String {
            val bytes = java.io.ByteArrayOutputStream(value.length)
            var i = 0
            while (i < value.length) {
                val ch = value[i]
                if (ch == '%') {
                    if (i + 2 >= value.length) throw DirectoryException(UNAVAILABLE, "非法百分号编码")
                    val hi = hexDigit(value[i + 1])
                    val lo = hexDigit(value[i + 2])
                    bytes.write((hi shl 4) or lo)
                    i += 3
                } else {
                    bytes.write(ch.code)
                    i++
                }
            }
            return bytes.toString("UTF-8")
        }

        private fun hexDigit(c: Char): Int = when (c) {
            in '0'..'9' -> c - '0'
            in 'a'..'f' -> c - 'a' + 10
            in 'A'..'F' -> c - 'A' + 10
            else -> throw DirectoryException(UNAVAILABLE, "非法百分号编码")
        }

        private val HEX = "0123456789ABCDEF".toCharArray()

        fun row(line: String): List<String> = line.split('\t').map { unescape(it) }

        fun decodeSnapshot(value: String): DirectorySnapshot {
            val lines = value.split('\n').filter { it.isNotEmpty() }
            if (lines.isEmpty()) throw DirectoryException(UNAVAILABLE, "空快照")
            val head = row(lines[0])
            if (head.size != 2 || head[0] != "snapshot") {
                throw DirectoryException(UNAVAILABLE, "快照首行非法")
            }
            val updated = numberLong(head[1])
            val devices = ArrayList<Device>()
            val sessions = ArrayList<DirectorySession>()
            for (line in lines.drop(1)) {
                val f = row(line)
                if (f.size != 6) throw DirectoryException(UNAVAILABLE, "快照行字段数量不符: " + f.size)
                when (f[0]) {
                    "device" -> devices += Device(
                        id = f[1],
                        name = f[2],
                        status = DeviceStatus.parse(f[3]),
                        lastSeen = numberLong(f[4]),
                        room = numberU32(f[5]),
                    )
                    "session" -> sessions += DirectorySession(
                        id = f[1],
                        controllerId = f[2],
                        targetId = f[3],
                        phase = f[4],
                        path = f[5],
                    )
                    else -> throw DirectoryException(UNAVAILABLE, "未知快照行类型: " + f[0])
                }
            }
            return DirectorySnapshot(updated, devices, sessions)
        }

        fun decodeGrant(value: String): ConnectionGrant {
            val f = row(value.trimEnd('\n', '\r'))
            if (f.size != 10) throw DirectoryException(UNAVAILABLE, "授权字段数量不符: " + f.size)
            return ConnectionGrant(
                id = f[0],
                secret = f[1],
                controllerId = f[2],
                targetId = f[3],
                targetName = f[4],
                signal = f[5],
                room = numberU32(f[6]),
                tcp = f[7].ifEmpty { null },
                tunnel = f[8].ifEmpty { null },
                ttlSecs = f[9].toLongOrNull() ?: throw DirectoryException(UNAVAILABLE, "非法 TTL"),
            )
        }

        private fun number(value: String): Int =
            value.toIntOrNull() ?: throw DirectoryException(UNAVAILABLE, "非法数字: " + value)

        private fun numberLong(value: String): Long =
            value.toLongOrNull() ?: throw DirectoryException(UNAVAILABLE, "非法数字: " + value)

        /** 32 位无符号整数（房间号）：0..4294967295。 */
        private fun numberU32(value: String): Long {
            val v = value.toLongOrNull() ?: throw DirectoryException(UNAVAILABLE, "非法数字: " + value)
            if (v < 0L || v > 0xFFFFFFFFL) throw DirectoryException(UNAVAILABLE, "房间号越界: " + value)
            return v
        }

        /** 服务端要求 device_id 为 16 位十六进制（Settings.Secure.ANDROID_ID 正好满足）。 */
        fun validDeviceId(value: String): Boolean =
            value.length == 16 && value.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
    }
}
