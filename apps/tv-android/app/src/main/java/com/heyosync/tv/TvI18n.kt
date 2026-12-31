package com.heyosync.tv

import android.content.Context
import java.util.Locale

/**
 * HeyoSync TV 轻量免重启多语言引擎（支持 zh-CN / en）：
 * - 从未连接过电脑时，自动按电视系统 Locale 匹配默认语言；
 * - 一旦收到电脑端 HELLO.lang 或实时 SET_LANGUAGE 控制帧，立即切换并持久化，无需重启 Activity。
 */
object TvI18n {
    private const val PREF_NAME = "heyosync_tv_prefs"
    private const val KEY_LANG = "ui_lang"

    @Volatile
    private var currentLang: String = "zh-CN"

    @Volatile
    private var persistedLang: String = "zh-CN"

    fun init(context: Context) {
        val prefs = context.getSharedPreferences(PREF_NAME, Context.MODE_PRIVATE)
        val saved = prefs.getString(KEY_LANG, null)
        val resolved = if (!saved.isNullOrBlank()) {
            normalize(saved)
        } else {
            val sys = Locale.getDefault().language.lowercase(Locale.ROOT)
            if (sys == "zh") "zh-CN" else "en"
        }
        persistedLang = resolved
        currentLang = resolved
    }

    fun normalize(raw: String?): String {
        val lower = raw?.trim()?.lowercase(Locale.ROOT) ?: return currentLang
        return if (lower == "en" || lower.startsWith("en-") || lower.startsWith("en_")) {
            "en"
        } else {
            "zh-CN"
        }
    }

    /** 未通过 PIN 鉴权前仅做临时内存预览，不落盘，防止局域网陌生设备篡改持久设置 */
    fun previewLanguage(raw: String) {
        currentLang = normalize(raw)
    }

    /** 鉴权拒绝或取消时还原为上次已持久化的信任语言 */
    fun revertPreview() {
        currentLang = persistedLang
    }

    /** 鉴权通过后正式生效并持久化至 SharedPreferences */
    fun setLanguage(context: Context, raw: String): Boolean {
        val next = normalize(raw)
        val changed = next != currentLang || next != persistedLang
        currentLang = next
        persistedLang = next
        context.getSharedPreferences(PREF_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_LANG, next)
            .apply()
        return changed
    }

    val isEnglish: Boolean
        get() = currentLang == "en"

    fun bufferingTitle(pct: Int): String = if (isEnglish) {
        if (pct > 0) "Buffering video… $pct%" else "Connecting & buffering video…"
    } else {
        if (pct > 0) "正在缓冲影片… $pct%" else "正在连接并缓冲影片…"
    }

    fun bufferingDetail(): String = if (isEnglish) {
        "Large remux files may take a few seconds. Switch to Compatible Transcode on PC if buffering persists."
    } else {
        "超大原盘首次加载可能需要数秒；如持续缓冲可在电脑端切换「兼容转码」"
    }

    fun mediaErrorTitle(): String = if (isEnglish) {
        "Unable to Play Directly"
    } else {
        "无法直接播放该影片"
    }

    fun mediaErrorFallback(): String = if (isEnglish) {
        "TV decoder failed. Please switch to Compatible Transcode on your PC."
    } else {
        "电视端解码失败，请在电脑端切换「兼容转码」"
    }

    fun curtainTitle(): String = if (isEnglish) "Privacy Screen Enabled" else "已开启黑屏遮罩"

    fun curtainSubtitle(): String = if (isEnglish) {
        "Playback will resume automatically once unmasked on PC"
    } else {
        "电脑端恢复画面后自动继续"
    }

    fun hudHint(): String = if (isEnglish) {
        "OK: Play/Pause · Left/Right: Seek ±15s · Back: Exit"
    } else {
        "确认键暂停/继续 · 左右键快进/后退 15 秒 · 返回键退出"
    }

    fun standbyStatus(port: Int, ffmpegAudioAvailable: Boolean): String = if (isEnglish) {
        val ext = if (ffmpegAudioAvailable) "DTS/AC3 ext ready" else "HW decoder ready"
        "Waiting for PC (TCP $port) · $ext · Press Back to exit cleanly"
    } else {
        val ext = if (ffmpegAudioAvailable) "DTS/AC3 扩展已就绪" else "硬解待命"
        "等待电脑端连接（TCP $port） · $ext · 按返回键退出不驻留后台"
    }

    fun connectedStatus(clientName: String): String = if (isEnglish) {
        "Connected to PC: $clientName"
    } else {
        "已连接电脑：$clientName"
    }

    fun pinBtnLabel(enabled: Boolean): String = if (isEnglish) {
        if (enabled) "New PC PIN: ON" else "New PC PIN: OFF"
    } else {
        if (enabled) "陌生设备 PIN：已开启" else "陌生设备 PIN：已关闭"
    }

    fun bootBtnLabel(enabled: Boolean): String = if (isEnglish) {
        if (enabled) "Launch on Boot: ON" else "Launch on Boot: OFF"
    } else {
        if (enabled) "开机进待机页：已开启" else "开机进待机页：已关闭"
    }

    fun clearTrustBtnLabel(count: Int): String = if (isEnglish) {
        "Trusted PCs ($count) · Clear"
    } else {
        "已信任电脑 ($count) · 清空"
    }

    fun pinChallengeText(clientName: String): String = if (isEnglish) {
        "New PC \"$clientName\" wants to cast. Enter PIN on PC or allow below:"
    } else {
        "新电脑「$clientName」请求投屏，可在电脑输入配对码或直接允许"
    }

    fun pinAllow(): String = if (isEnglish) "Allow & Trust Forever" else "允许并永久信任"

    fun pinReject(): String = if (isEnglish) "Deny" else "拒绝"

    fun pinWrongMessage(): String = if (isEnglish) {
        "Incorrect PIN. Please check the 4-digit code shown on TV."
    } else {
        "配对码错误，请核对电视屏幕上的 4 位数字"
    }

    fun defaultMediaTitle(): String = if (isEnglish) "Now Playing" else "正在播放"

    fun externalSubtitleLabel(): String = if (isEnglish) "External Subtitle" else "外挂字幕"

    fun playerErrorOom(): String = if (isEnglish) {
        "Insufficient TV memory to buffer this large remux. Switch to Compatible Transcode on PC."
    } else {
        "电视内存不足，无法直接缓冲该超大原盘，请在电脑端切换「兼容转码」"
    }

    fun playerErrorVideoUnsupported(): String = if (isEnglish) {
        "TV hardware does not support this video format (e.g. 4K 10-bit / Dolby Vision). Switch to Compatible Transcode on PC."
    } else {
        "电视硬件不支持该影片的高规格编码（如 4K 10-bit / 杜比视界 / 高码率），请在电脑端切换「兼容转码」"
    }

    fun playerErrorAudioUnsupported(): String = if (isEnglish) {
        "TV does not support this audio track (e.g. TrueHD / DTS-HD). Switch to Audio Compat or Compatible Transcode on PC."
    } else {
        "电视不支持该影片音轨（如 TrueHD / DTS-HD），请在电脑端切换「仅转音频」或「兼容转码」"
    }

    fun playerErrorNetwork(): String = if (isEnglish) {
        "LAN stream timed out or bandwidth insufficient. Switch to Compatible Transcode on PC."
    } else {
        "局域网拉流超时或带宽不足（60GB 高码率原盘易超出百兆网口上限），请在电脑端切换「兼容转码」"
    }

    fun playerErrorContainer(): String = if (isEnglish) {
        "TV player cannot parse this container format. Switch to Compatible Transcode on PC."
    } else {
        "电视播放器无法解析该封装格式，请在电脑端切换「兼容转码」"
    }

    fun playerErrorGeneric(codeName: String): String = if (isEnglish) {
        "TV playback failed ($codeName). Try switching to Compatible Transcode on PC."
    } else {
        "电视端播放失败（$codeName），建议在电脑端切换「兼容转码」重试"
    }
}
