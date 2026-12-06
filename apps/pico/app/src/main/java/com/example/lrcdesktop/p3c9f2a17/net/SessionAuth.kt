package com.example.lrcdesktop.p3c9f2a17.net

import java.security.MessageDigest
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * 账号会话的双向证词，逐函数对齐 D:\lrc\crates\lrc-transport\src\account.rs。
 *
 * 转录内容固定为：角色标签 || 编码后的 SESSION_HELLO || 编码后的 SERVER_HELLO，
 * 用目录下发的、仅用于本次会话的密钥做 HMAC-SHA256。
 */
object SessionAuth {
    const val ROLE_HOST = "LRC/session/v1/host"
    const val ROLE_CONTROLLER = "LRC/session/v1/controller"

    fun proof(secret: String, role: String, sessionHello: ByteArray, serverHello: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(secret.toByteArray(Charsets.UTF_8), "HmacSHA256"))
        mac.update(role.toByteArray(Charsets.UTF_8))
        mac.update(sessionHello)
        mac.update(serverHello)
        return mac.doFinal()
    }

    /** 被控端应当下发的证词。 */
    fun hostProof(secret: String, sessionHello: ByteArray, serverHello: ByteArray): ByteArray =
        proof(secret, ROLE_HOST, sessionHello, serverHello)

    /** 主控端应当回送的证词。 */
    fun controllerProof(secret: String, sessionHello: ByteArray, serverHello: ByteArray): ByteArray =
        proof(secret, ROLE_CONTROLLER, sessionHello, serverHello)

    fun verifyHost(secret: String, sessionHello: ByteArray, serverHello: ByteArray, tag: ByteArray): Boolean =
        MessageDigest.isEqual(hostProof(secret, sessionHello, serverHello), tag)

    /** 目录下发的 32 位十六进制会话 ID → 16 字节 client_id。 */
    fun parseId(text: String): ByteArray? {
        if (text.length != 32) return null
        val out = ByteArray(16)
        for (i in 0 until 16) {
            val hi = hex(text[i * 2]) ?: return null
            val lo = hex(text[i * 2 + 1]) ?: return null
            out[i] = ((hi shl 4) or lo).toByte()
        }
        return out
    }

    /** 目录下发的会话密钥是 64 位十六进制。 */
    fun validSecret(secret: String): Boolean = secret.length == 64 && secret.all { hex(it) != null }

    private fun hex(c: Char): Int? = when (c) {
        in '0'..'9' -> c - '0'
        in 'a'..'f' -> c - 'a' + 10
        in 'A'..'F' -> c - 'A' + 10
        else -> null
    }
}
