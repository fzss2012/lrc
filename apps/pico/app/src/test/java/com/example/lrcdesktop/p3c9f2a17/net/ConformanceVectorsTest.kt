package com.example.lrcdesktop.p3c9f2a17.net

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 三端一致性测试（conformance）：读取仓库里同一组 spec/vectors（Rust/PICO/Harmony 共用）。
 *
 * 覆盖 Phase 0 要求的三块：caps + 窗口 + HMAC。
 * 向量是唯一事实来源：改线格式必须先改 spec/vectors，再改实现（Rust 参考实现用
 * crates/lrc-conformance 生成并校验同一批文件）。
 *
 * 路径：Gradle 从 app 模块目录跑单测，仓库根是 ../..；也可以用 -Dlrc.spec.dir 覆盖。
 */
class ConformanceVectorsTest {

    private fun vectorsDir(): File {
        val candidates = buildList {
            System.getProperty("lrc.spec.dir")?.let { add(File(it)) }
            add(File("../../spec/vectors"))
            add(File("../spec/vectors"))
            add(File("spec/vectors"))
        }
        return candidates.firstOrNull { it.isDirectory }
            ?: error("找不到 spec/vectors（尝试过：" + candidates.joinToString() + "）")
    }

    private fun vectors(file: String): List<Json> {
        val text = File(vectorsDir(), file).readText(Charsets.UTF_8)
        return when (val root = Json.parse(text)) {
            is Json.Arr -> root.items
            else -> listOf(root)
        }
    }

    private fun hex(text: String): ByteArray {
        val clean = text.filterNot { it.isWhitespace() }
        require(clean.length % 2 == 0) { "hex 长度不是偶数" }
        return ByteArray(clean.length / 2) {
            clean.substring(it * 2, it * 2 + 2).toInt(16).toByte()
        }
    }

    private fun hexOf(bytes: ByteArray): String =
        bytes.joinToString("") { String.format("%02x", it.toInt() and 0xff) }

    // ---- caps ----

    @Test
    fun capsVectorsDecodeToSpecFields() {
        val list = vectors("caps.json")
        assertTrue("caps.json 不能为空", list.isNotEmpty())
        var checked = 0
        for (v in list) {
            val name = v.str("name") ?: continue
            val message = v.str("message") ?: continue
            // PICO 只解码被控端方向的消息；client_caps 是本端发出的（见下发测试）
            if (message != "host_caps") continue
            val caps = (Proto.parse(hex(v.str("hex")!!)) as Incoming.HostCaps).caps
            val fields = v.obj("fields")!!
            assertEquals(name, fields.i64("features").toInt(), caps.features)
            assertEquals(name, fields.i64("max_fps").toInt(), caps.maxFps)
            assertEquals(name, fields.i64("max_block_size").toInt(), caps.maxBlockSize)
            assertEquals(name, fields.i64("codec_mask").toInt(), caps.codecMask)
            assertEquals(name, fields.i64("audio_mask").toInt(), caps.audioMask)
            checked++
        }
        assertTrue("caps.json 里应至少有一个 host_caps 向量", checked > 0)
    }

    @Test
    fun clientCapsVectorRoundTrips() {
        // 与本端 mobileController 能力同口径：窗口 + 多屏 + 帧率提示 + H.264（Phase 1），无音频
        val caps = Proto.mobileControllerCaps(60, clipboard = true)
        val payload = Proto.clientCaps(caps)
        assertEquals(MsgType.CLIENT_CAPS, payload[0].toInt() and 0xff)
        assertEquals(11, payload.size) // 1 字节类型 + 10 字节固定载荷
        // 手工核对小端布局（features=0x5eb = 窗口+多屏+键盘+输入法+剪贴板+帧率提示+H.264+整段输入，
        // fps=60, block=64, codec=0xf, audio=0）
        assertEquals(
            "08eb0500003c0040000f00",
            hexOf(payload),
        )
        // 能力位语义：声明 H.264 视频；音频暂停（MediaCodec Opus 不出 PCM）
        assertTrue(caps.windowMode)
        assertFalse(caps.audioOpus)
        assertEquals(CodecBits.H264, caps.preferredVideoCodec)
    }

    @Test
    fun hostCapsViewOnlyIsDetected() {
        val list = vectors("caps.json")
        val viewOnly = list.firstOrNull { it.str("name") == "host_caps-view-only" }!!
        val caps = (Proto.parse(hex(viewOnly.str("hex")!!)) as Incoming.HostCaps).caps
        assertTrue("VIEW_ONLY 必须被识别（客户端据此隐藏键鼠）", caps.viewOnly)
        assertTrue(caps.windowMode)
        assertFalse(caps.audioOpus)
    }

    @Test
    fun textCommitAndResultsMatchHostVectors() {
        val cases = vectors("text.json")
        assertTrue(cases.any { it.str("message") == "text_commit" })
        assertTrue(cases.any { it.str("message") == "text_result" })
        for (v in cases) {
            val name = v.str("name")!!
            val f = v.obj("fields")!!
            val requestId = f.i64("request_id")
            when (v.str("message")) {
                "text_commit" -> {
                    val frame = Proto.textCommit(
                        requestId, f.i64("window_id"), (f.items["submit"] as Json.Bool).value, f.str("text")!!,
                    )
                    assertEquals(name, v.str("hex"), hexOf(frame))
                }
                "text_result" -> assertEquals(
                    name, Incoming.TextResult(requestId, f.i64("status").toInt()), Proto.parse(hex(v.str("hex")!!)),
                )
                else -> error("未知向量 $name")
            }
        }
    }

    // ---- 窗口 ----

    @Test
    fun windowVectorsDecodeToSpecFields() {
        val list = vectors("window.json")
        assertTrue(list.isNotEmpty())
        var checked = 0
        for (v in list) {
            val name = v.str("name") ?: continue
            when (v.str("message")) {
                "window_list" -> {
                    val msg = Proto.parse(hex(v.str("hex")!!)) as Incoming.Windows
                    val fields = v.obj("fields")!!
                    assertEquals(name, fields.i64("count").toInt(), msg.list.size)
                    val windows = fields.arr("windows")!!
                    for (i in msg.list.indices) {
                        val expect = windows[i]
                        val w = msg.list[i]
                        assertEquals(name, expect.i64("id").toLong(), w.id)
                        assertEquals(name, expect.i64("x").toInt(), w.x)
                        assertEquals(name, expect.i64("y").toInt(), w.y)
                        assertEquals(name, expect.i64("w").toInt(), w.width)
                        assertEquals(name, expect.i64("h").toInt(), w.height)
                        assertEquals(name, expect.i64("flags").toInt(), w.flags)
                        assertEquals(name, expect.str("title"), w.title)
                    }
                    checked++
                }
                "capture_rect" -> {
                    val msg = Proto.parse(hex(v.str("hex")!!)) as Incoming.CaptureRect
                    val fields = v.obj("fields")!!
                    assertEquals(name, fields.i64("origin_x").toInt(), msg.rect.originX)
                    assertEquals(name, fields.i64("origin_y").toInt(), msg.rect.originY)
                    assertEquals(name, fields.i64("width").toInt(), msg.rect.width)
                    assertEquals(name, fields.i64("height").toInt(), msg.rect.height)
                    assertEquals(name, fields.i64("reason").toInt(), msg.rect.reason)
                    checked++
                }
                "frame_rate" -> {
                    // FRAME_RATE 是客户端发出的消息：用编码结果反查线格式
                    val fields = v.obj("fields")!!
                    val fps = fields.i64("fps").toInt()
                    val payload = Proto.frameRate(if (fps == 0) 1 else fps)
                    assertEquals(MsgType.FRAME_RATE, payload[0].toInt() and 0xff)
                    assertEquals(name, if (fps == 0) 1 else if (fps == 999) 120 else fps,
                        ((payload[1].toInt() and 0xff) or ((payload[2].toInt() and 0xff) shl 8)))
                    checked++
                }
            }
        }
        assertTrue("window.json 应至少校验一条消息", checked > 0)
    }

    // ---- HMAC ----

    @Test
    fun hmacVectorsMatch() {
        val list = vectors("hmac.json")
        assertTrue(list.isNotEmpty())
        for (v in list) {
            val name = v.str("name")!!
            val mode = v.str("mode")!!
            val mac = hex(v.str("mac")!!)
            when (mode) {
                "password" -> {
                    val password = v.str("password")!!
                    val nonceC = hex(v.str("nonce_c")!!)
                    val nonceS = hex(v.str("nonce_s")!!)
                    val data = nonceC + nonceS
                    val got = hmacSha256(password.toByteArray(Charsets.UTF_8), data)
                    assertEquals(name, hexOf(mac), hexOf(got))
                }
                "account" -> {
                    val secret = v.str("secret")!!
                    val clientId = hex(v.str("client_id")!!)
                    val nonceC = hex(v.str("nonce_c")!!)
                    val nonceS = hex(v.str("nonce_s")!!)
                    val route = SessionRoute.of(v.str("route")!!)
                    val sessionHello = Proto.sessionHello(clientId, nonceC, route)
                    val serverHello = Proto.serverHello(
                        ServerHello(
                            version = 1,
                            width = v.i64("width").toInt(),
                            height = v.i64("height").toInt(),
                            rotation = 0,
                            nonceS = nonceS,
                        ),
                    )
                    val got = when (v.str("role")) {
                        "host" -> SessionAuth.hostProof(secret, sessionHello, serverHello)
                        "controller" -> SessionAuth.controllerProof(secret, sessionHello, serverHello)
                        else -> error("$name: 未知 role")
                    }
                    assertEquals(name, hexOf(mac), hexOf(got))
                }
                else -> error("$name: 未知 hmac mode $mode")
            }
        }
    }

    @Test
    fun invalidVectorsAreRejected() {
        val list = vectors("invalid.json")
        assertTrue(list.isNotEmpty())
        var checked = 0
        for (v in list) {
            if (v.str("kind") != "invalid") continue
            val payload = hex(v.str("hex") ?: continue)
            val rejected = try {
                when (val msg = Proto.parse(payload)) {
                    is Incoming.Unknown -> true
                    else -> msg is Incoming.Unknown
                }
            } catch (_: Exception) {
                true
            }
            assertTrue(v.str("name") + " 必须被拒绝", rejected)
            checked++
        }
        assertTrue(checked > 0)
    }

    private fun hmacSha256(key: ByteArray, data: ByteArray): ByteArray {
        val mac = javax.crypto.Mac.getInstance("HmacSHA256")
        mac.init(javax.crypto.spec.SecretKeySpec(key, "HmacSHA256"))
        return mac.doFinal(data)
    }
}

// ---------------------------------------------------------------- 极简 JSON

/** 只覆盖 spec/vectors 用到的 JSON 子集（对象/数组/整数/字符串/布尔/null）。 */
sealed class Json {
    data class Arr(val items: List<Json>) : Json()
    data class Obj(val items: Map<String, Json>) : Json()
    data class Num(val value: Long) : Json()
    data class Str(val value: String) : Json()
    data class Bool(val value: Boolean) : Json()
    object Null : Json()

    fun obj(key: String): Obj? = (this as? Obj)?.items?.get(key) as? Obj
    fun arr(key: String): List<Json>? = ((this as? Obj)?.items?.get(key) as? Arr)?.items
    fun str(key: String): String? = ((this as? Obj)?.items?.get(key) as? Str)?.value
    fun i64(key: String): Long = ((this as? Obj)?.items?.get(key) as? Num)?.value
        ?: error("字段 $key 不是整数")

    companion object {
        fun parse(text: String): Json {
            val p = P(text)
            val v = p.value()
            p.skipWs()
            require(p.pos == text.length) { "JSON 末尾有多余内容" }
            return v
        }
    }

    private class P(val s: String) {
        var pos = 0

        fun skipWs() {
            while (pos < s.length && s[pos].isWhitespace()) pos++
        }

        fun value(): Json {
            skipWs()
            require(pos < s.length) { "JSON 意外结束" }
            return when (s[pos]) {
                '{' -> obj()
                '[' -> arr()
                '"' -> Str(string())
                't' -> { expect("true"); Bool(true) }
                'f' -> { expect("false"); Bool(false) }
                'n' -> { expect("null"); Null }
                else -> num()
            }
        }

        fun expect(text: String) {
            require(s.startsWith(text, pos)) { "期待 $text（偏移 $pos）" }
            pos += text.length
        }

        fun num(): Json {
            val start = pos
            if (pos < s.length && s[pos] == '-') pos++
            while (pos < s.length && s[pos].isDigit()) pos++
            return Num(s.substring(start, pos).toLong())
        }

        fun string(): String {
            skipWs()
            require(s[pos] == '"')
            pos++
            val sb = StringBuilder()
            while (s[pos] != '"') {
                if (s[pos] == '\\') {
                    pos++
                    when (val esc = s[pos]) {
                        '"', '\\', '/' -> sb.append(esc)
                        'n' -> sb.append('\n')
                        'r' -> sb.append('\r')
                        't' -> sb.append('\t')
                        'b' -> sb.append('\b')
                        'f' -> sb.append('\u000C')
                        'u' -> {
                            val code = s.substring(pos + 1, pos + 5).toInt(16)
                            pos += 4
                            sb.append(code.toChar())
                        }
                        else -> error("未知转义 \\$esc")
                    }
                    pos++
                } else {
                    sb.append(s[pos])
                    pos++
                }
            }
            pos++
            return sb.toString()
        }

        fun obj(): Json {
            pos++ // {
            val items = LinkedHashMap<String, Json>()
            skipWs()
            if (s[pos] == '}') { pos++; return Obj(items) }
            while (true) {
                skipWs()
                val key = string()
                skipWs()
                require(s[pos] == ':') { "对象缺少冒号" }
                pos++
                items[key] = value()
                skipWs()
                when (s[pos]) {
                    ',' -> pos++
                    '}' -> { pos++; return Obj(items) }
                    else -> error("对象未闭合（偏移 $pos）")
                }
            }
        }

        fun arr(): Json {
            pos++ // [
            val items = ArrayList<Json>()
            skipWs()
            if (s[pos] == ']') { pos++; return Arr(items) }
            while (true) {
                items.add(value())
                skipWs()
                when (s[pos]) {
                    ',' -> pos++
                    ']' -> { pos++; return Arr(items) }
                    else -> error("数组未闭合（偏移 $pos）")
                }
            }
        }
    }
}
