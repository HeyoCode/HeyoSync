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
    fun setLanguage(context: Context, raw: String) {
        val next = normalize(raw)
        currentLang = next
        persistedLang = next
        context.getSharedPreferences(PREF_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_LANG, next)
            .apply()
    }

    fun noLanConnection(): String = if (isEnglish) "Waiting for LAN" else "未连接局域网"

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

    fun playerErrorOom(inTranscode: Boolean = false): String = if (isEnglish) {
        if (inTranscode) "Insufficient TV memory during stream playback. Try restarting the TV app."
        else "Insufficient TV memory to buffer this large file. Switching to GPU compatible mode is recommended."
    } else {
        if (inTranscode) "电视可用内存不足导致播放中断，建议退出重开电视端后重试"
        else "电视内存不足，无法直接缓冲该大体积原盘，建议切换「1080p 兼容」模式"
    }

    fun playerErrorVideoUnsupported(inTranscode: Boolean = false): String = if (isEnglish) {
        if (inTranscode) "TV hardware decoder rejected this stream profile. Try switching to 1080p mode on PC."
        else "TV hardware does not support this video format. Switch to GPU compatible mode on PC."
    } else {
        if (inTranscode) "电视解码器不支持当前转码流规格，请在电脑端切换「1080p 兼容」重试"
        else "电视硬件不支持该影片编码规格，可在电脑端切换「兼容转码」播放"
    }

    fun playerErrorAudioUnsupported(): String = if (isEnglish) {
        "TV does not support this audio track (e.g. TrueHD / DTS-HD). Switch to Audio Compat on PC."
    } else {
        "电视不支持该音轨格式（如 TrueHD / DTS-HD），可在电脑端切换「仅转音频」"
    }

    fun playerErrorConnectBlocked(): String = if (isEnglish) {
        "Cannot connect to PC media port — check Windows Firewall inbound rule on PC or router AP isolation."
    } else {
        "无法连入电脑媒体服务端口，请检查电脑 Windows 防火墙放行状态或路由器 AP 隔离"
    }

    fun playerErrorHttpStatus(code: Int, inTranscode: Boolean): String = if (isEnglish) {
        if (inTranscode) "PC transcode service returned HTTP $code. Check FFmpeg/GPU status or try Direct Play."
        else "PC media server returned HTTP $code. Verify the local video file is still accessible."
    } else {
        if (inTranscode) "电脑端转码服务返回异常 (HTTP $code)，请在电脑端排查显卡/FFmpeg 状态或试播「原画」"
        else "电脑端媒体服务返回异常 (HTTP $code)，请确认本地视频文件未被移动或占用"
    }

    fun playerErrorStreamInterrupted(inTranscode: Boolean): String = if (isEnglish) {
        if (inTranscode) "LAN stream read timed out or PC transcode stalled."
        else "LAN stream read timed out or network jitter occurred. Try GPU compatible mode if bitrate is too high."
    } else {
        if (inTranscode) "局域网读取超时或电脑转码分片中断，请检查网络连接与电脑负载"
        else "局域网读取超时或无线抖动；若片源码率过高可切换「兼容转码」"
    }

    fun playerErrorContainer(inTranscode: Boolean = false): String = if (isEnglish) {
        if (inTranscode) "TV player failed to parse stream segment."
        else "TV player cannot parse this container format. Switch to GPU compatible mode on PC."
    } else {
        if (inTranscode) "电视播放器解析转码分片异常，建议切换其他播放模式重试"
        else "电视播放器无法解析该封装格式，可在电脑端切换「兼容转码」"
    }

    fun playerErrorGeneric(codeName: String, inTranscode: Boolean = false): String = if (isEnglish) {
        if (inTranscode) "TV playback failed ($codeName). Check Diagnostics on PC."
        else "TV playback failed ($codeName). Try GPU compatible mode on PC."
    } else {
        if (inTranscode) "电视端播放中断（$codeName），可在电脑端打开「体检排查」查看原因"
        else "电视端播放失败（$codeName），可在电脑端尝试切换「兼容转码」"
    }
}
