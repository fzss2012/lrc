package com.example.lrcdesktop.p3c9f2a17.net

import android.content.Context
import android.os.Build
import android.provider.Settings
import java.security.SecureRandom

/**
 * 账号登录状态与本机登记信息（对应 Windows 面板的登录凭据持久化）。
 *
 * 服务端要求 device_id 是 16 位十六进制，Android 的 ANDROID_ID 正好满足；
 * 拿不到时生成一次并固定下来，保证"设备身份不随网络变化"。
 *
 * 注意：token 目前明文存在应用私有 SharedPreferences，正式发布应换系统凭据存储。
 */
class AccountPrefs(context: Context) {
    private val app = context.applicationContext
    private val prefs = app.getSharedPreferences("lrc.account", Context.MODE_PRIVATE)

    data class Saved(val token: String, val account: String, val name: String, val deviceId: String)

    /** 上次登录用过的账号名：登录页预填，用户只需输密码。 */
    fun savedAccount(): String = prefs.getString(KEY_ACCOUNT, "").orEmpty()

    /** 登录尝试时就记住账号，这样即使失败/失效也不用重输。 */
    fun rememberAccount(account: String) {
        prefs.edit().putString(KEY_ACCOUNT, account).apply()
    }

    fun load(): Saved? {
        val token = prefs.getString(KEY_TOKEN, null)?.trim().orEmpty()
        if (token.isEmpty()) return null
        return Saved(
            token = token,
            account = prefs.getString(KEY_ACCOUNT, "").orEmpty(),
            name = name(),
            deviceId = deviceId(),
        )
    }

    fun save(token: String, account: String, name: String) {
        prefs.edit()
            .putString(KEY_TOKEN, token)
            .putString(KEY_ACCOUNT, account)
            .putString(KEY_NAME, name)
            .apply()
    }

    /** 退出登录：清凭据但**保留账号名**，下次登录只需输密码。 */
    fun clear() {
        prefs.edit().remove(KEY_TOKEN).apply()
    }

    /** 本机显示名，默认用头显型号。 */
    fun name(): String {
        prefs.getString(KEY_NAME, null)?.takeIf { it.isNotBlank() }?.let { return it }
        val fallback = (Build.MANUFACTURER + " " + Build.MODEL).trim()
        return if (fallback.isEmpty()) "PICO 头显" else fallback
    }

    fun rename(name: String) {
        prefs.edit().putString(KEY_NAME, name).apply()
    }

    /** 稳定的设备 ID（16 位十六进制）。 */
    fun deviceId(): String {
        prefs.getString(KEY_DEVICE_ID, null)?.takeIf { DirectoryClient.validDeviceId(it) }?.let { return it }
        val androidId = try {
            Settings.Secure.getString(app.contentResolver, Settings.Secure.ANDROID_ID)
        } catch (e: Exception) {
            null
        }
        val id = androidId?.takeIf { DirectoryClient.validDeviceId(it) } ?: randomId()
        prefs.edit().putString(KEY_DEVICE_ID, id).apply()
        return id
    }

    private fun randomId(): String {
        val bytes = ByteArray(8)
        SecureRandom().nextBytes(bytes)
        val out = StringBuilder(16)
        for (b in bytes) {
            val v = b.toInt() and 0xFF
            out.append("0123456789abcdef"[v shr 4])
            out.append("0123456789abcdef"[v and 0xF])
        }
        return out.toString()
    }

    companion object {
        private const val KEY_TOKEN = "token"
        private const val KEY_ACCOUNT = "account"
        private const val KEY_NAME = "name"
        private const val KEY_DEVICE_ID = "device_id"
    }
}
