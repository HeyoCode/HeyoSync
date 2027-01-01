package com.heyosync.tv

import android.content.Context
import android.content.SharedPreferences

/**
 * 信任白名单与 TV 端偏好存储：
 * - 首次陌生电脑接入需 4 位 PIN 或遥控器点击确认，确认后永久记录 clientId+pubkeyFp 免再打扰；
 * - 家庭私有网络可在 TV 端设置页一键关闭 PIN 校验；
 * - 默认关闭开机自启，仅用户显式打开才生效。
 */
class TrustStore(context: Context) {
    private val prefs: SharedPreferences =
        context.getSharedPreferences("heyosync_tv_prefs", Context.MODE_PRIVATE)

    var requirePinForNewClient: Boolean
        @Synchronized get() = prefs.getBoolean(KEY_REQUIRE_PIN, true)
        @Synchronized set(value) = prefs.edit().putBoolean(KEY_REQUIRE_PIN, value).apply()

    var autoStartOnBoot: Boolean
        @Synchronized get() = prefs.getBoolean(KEY_AUTO_BOOT, false)
        @Synchronized set(value) = prefs.edit().putBoolean(KEY_AUTO_BOOT, value).apply()

    @Synchronized
    fun isTrusted(clientId: String, pubkeyFp: String): Boolean {
        if (!requirePinForNewClient) return true
        val key = makeEntry(clientId, pubkeyFp)
        val set = prefs.getStringSet(KEY_TRUSTED_SET, emptySet()) ?: emptySet()
        return set.contains(key)
    }

    @Synchronized
    fun trustClient(clientId: String, pubkeyFp: String) {
        val current = (prefs.getStringSet(KEY_TRUSTED_SET, emptySet()) ?: emptySet()).toMutableSet()
        current.add(makeEntry(clientId, pubkeyFp))
        prefs.edit().putStringSet(KEY_TRUSTED_SET, current).apply()
    }

    @Synchronized
    fun trustedCount(): Int {
        return (prefs.getStringSet(KEY_TRUSTED_SET, emptySet()) ?: emptySet()).size
    }

    @Synchronized
    fun clearAllTrusted() {
        prefs.edit().remove(KEY_TRUSTED_SET).apply()
    }

    private fun makeEntry(clientId: String, pubkeyFp: String): String {
        return "${clientId.trim()}|${pubkeyFp.trim().lowercase()}"
    }

    companion object {
        private const val KEY_REQUIRE_PIN = "require_pin_for_new"
        private const val KEY_AUTO_BOOT = "auto_start_on_boot"
        private const val KEY_TRUSTED_SET = "trusted_clients"
    }
}
