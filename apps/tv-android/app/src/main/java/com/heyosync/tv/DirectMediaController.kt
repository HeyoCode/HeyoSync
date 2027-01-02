package com.heyosync.tv

import android.content.Context
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Tracks
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.ui.CaptionStyleCompat
import androidx.media3.ui.PlayerView
import org.json.JSONArray
import org.json.JSONObject

/**
 * 本地高清影片直推与按需点播 fMP4 HLS 控制器（基于 Jetpack Media3 ExoPlayer）：
 * 1) 依据设备真实物理内存动态配置缓冲池（24 / 48 / 80 MB），在防止老电视 OOM 的同时显著提升 60GB 原盘抗抖动能力；
 * 2) 原生支持点播 fMP4 HLS（.m3u8），全长进度条、快进/快退与独立 WebVTT 字幕轨均由 ExoPlayer 原生秒级调度；
 * 3) 所有 ExoPlayer 访问严格固定在主线程，通过 @Volatile telemetrySnapshot 无锁供后台遥测线程读取。
 */
class DirectMediaController(
    private val context: Context,
    private val onStatusChange: (state: String, bufferedPct: Int, errorMsg: String?) -> Unit = { _, _, _ -> }
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var player: ExoPlayer? = null
    var ffmpegAudioAvailable: Boolean = false
        private set
    @Volatile var isTranscodeStream: Boolean = false
        private set
    @Volatile var isHlsStream: Boolean = false
        private set

    /** 仅老式无定长单流 /transcode/ 需要回传桌面端重定位 FFmpeg；点播 HLS 与原画直推均支持原生秒跳 */
    val isLegacyTsTranscodeStream: Boolean
        get() = isTranscodeStream && !isHlsStream

    @Volatile private var playbackStateLabel: String = "IDLE"
    @Volatile private var lastErrorMessage: String? = null
    @Volatile private var lastErrorCategory: String? = null
    @Volatile private var audioFallbackAttempted: Boolean = false
    @Volatile private var currentMediaSeq: Long = 0L
    @Volatile private var initialStartMs: Long = 0L
    @Volatile private var pendingSubTrackIndex: Int? = null
    @Volatile private var telemetrySnapshot: String = emptyTelemetryJson()

    private val appVer: String by lazy {
        runCatching {
            context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: "0.1.9"
        }.getOrDefault("0.1.9")
    }

    private val totalRamMb: Int by lazy {
        LowLatencyVideoDecoder.queryTotalRamMb(context)
    }

    private val snapshotTicker = object : Runnable {
        override fun run() {
            if (player != null) {
                refreshTelemetryOnMainThread()
                mainHandler.postDelayed(this, 500L)
            }
        }
    }

    init {
        // 同时校验 Java 包装类与底层 libffmpegJNI.so Native 库真正加载可用（杜绝 API 21~23 老电视谎报支持 DTS/AC3）
        ffmpegAudioAvailable = runCatching {
            Class.forName("androidx.media3.decoder.ffmpeg.FfmpegAudioRenderer")
            val libCls = Class.forName("androidx.media3.decoder.ffmpeg.FfmpegLibrary")
            (libCls.getMethod("isAvailable").invoke(null) as? Boolean) == true
        }.getOrDefault(false)
    }

    fun attachAndPlay(
        playerView: PlayerView,
        url: String,
        subUrl: String?,
        mediaSeq: Long = 0L,
        startMs: Long = 0L
    ) {
        stop()
        currentMediaSeq = mediaSeq
        initialStartMs = startMs.coerceAtLeast(0L)
        lastErrorMessage = null
        lastErrorCategory = null
        audioFallbackAttempted = false
        pendingSubTrackIndex = null
        isHlsStream = url.contains("/hls/") || url.substringBefore('?').endsWith(".m3u8", ignoreCase = true)
        isTranscodeStream = url.contains("/transcode/") || isHlsStream
        playbackStateLabel = "BUFFERING"
        // 在 ExoPlayer 初始化耗时窗口内立即刷新快照（带最新 media_seq 与 BUFFERING），杜绝后台线程发出旧 IDLE 假“播放中”
        refreshTelemetryOnMainThread()
        onStatusChange("BUFFERING", 0, null)

        val renderersFactory = DefaultRenderersFactory(context).apply {
            setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
            setEnableDecoderFallback(true)
        }

        // 依据设备物理内存与流类型自适应分配缓冲上限，大幅降低 60GB 原盘与 HLS 点播的局域网抖动卡顿
        val loadControl = if (isLegacyTsTranscodeStream) {
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(1_500, 6_000, 500, 1_500)
                .setTargetBufferBytes(16 * 1024 * 1024)
                .setPrioritizeTimeOverSizeThresholds(true)
                .build()
        } else {
            val (minMs, maxMs, targetBytes) = when {
                totalRamMb < 1800 -> Triple(2_000, 10_000, 24 * 1024 * 1024)
                totalRamMb <= 3200 -> Triple(2_500, 18_000, 48 * 1024 * 1024)
                else -> Triple(2_500, 25_000, 80 * 1024 * 1024)
            }
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(minMs, maxMs, 1_000, 2_000)
                .setTargetBufferBytes(targetBytes)
                .setPrioritizeTimeOverSizeThresholds(true)
                .build()
        }

        // 局域网 TCP 建连 5 秒快速失败（被电脑防火墙丢包时无需干等 18 秒），读取保留 22 秒容忍冷启动转码切片
        val httpFactory = DefaultHttpDataSource.Factory()
            .setConnectTimeoutMs(5_000)
            .setReadTimeoutMs(22_000)
            .setAllowCrossProtocolRedirects(true)
            .setKeepPostFor302Redirects(false)
            .setUserAgent("HeyoSyncTV/$appVer")

        val exo = ExoPlayer.Builder(context, renderersFactory)
            .setLoadControl(loadControl)
            .setMediaSourceFactory(DefaultMediaSourceFactory(httpFactory))
            .build()

        exo.addListener(object : Player.Listener {
            override fun onPlaybackStateChanged(playbackState: Int) {
                val pct = exo.bufferedPercentage.coerceIn(0, 100)
                when (playbackState) {
                    Player.STATE_BUFFERING -> {
                        playbackStateLabel = "BUFFERING"
                        onStatusChange("BUFFERING", pct, null)
                    }
                    Player.STATE_READY -> {
                        lastErrorMessage = null
                        lastErrorCategory = null
                        playbackStateLabel = if (exo.isPlaying) "PLAYING" else "PAUSED"
                        onStatusChange(playbackStateLabel, pct, null)
                    }
                    Player.STATE_ENDED -> {
                        playbackStateLabel = "STOPPED"
                        onStatusChange("STOPPED", 100, null)
                    }
                    Player.STATE_IDLE -> {
                        if (lastErrorMessage == null) {
                            playbackStateLabel = "IDLE"
                        }
                    }
                }
                refreshTelemetryOnMainThread()
            }

            override fun onIsPlayingChanged(isPlaying: Boolean) {
                if (exo.playbackState == Player.STATE_READY) {
                    playbackStateLabel = if (isPlaying) "PLAYING" else "PAUSED"
                    onStatusChange(playbackStateLabel, exo.bufferedPercentage.coerceIn(0, 100), null)
                }
                refreshTelemetryOnMainThread()
            }

            override fun onTracksChanged(tracks: Tracks) {
                val pending = pendingSubTrackIndex
                if (pending != null) {
                    if (pending < 0) {
                        exo.trackSelectionParameters = exo.trackSelectionParameters
                            .buildUpon()
                            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                            .build()
                        pendingSubTrackIndex = null
                    } else if (selectTrackByIndex(C.TRACK_TYPE_TEXT, pending)) {
                        pendingSubTrackIndex = null
                    }
                }
                refreshTelemetryOnMainThread()
            }

            override fun onPositionDiscontinuity(
                oldPosition: Player.PositionInfo,
                newPosition: Player.PositionInfo,
                reason: Int
            ) {
                refreshTelemetryOnMainThread()
            }

            override fun onPlayerError(error: PlaybackException) {
                Log.e(TAG, "ExoPlayer 播放异常 code=${error.errorCodeName}: ${error.message}", error)

                if (!audioFallbackAttempted && isAudioDecoderError(error)) {
                    audioFallbackAttempted = true
                    val fallbackAudioIdx = findSupportedAudioTrackIndex(exo)
                    if (fallbackAudioIdx != null) {
                        Log.i(TAG, "主音轨硬解受阻，自动降级切换至兼容副音轨 index=$fallbackAudioIdx")
                        selectTrackByIndex(C.TRACK_TYPE_AUDIO, fallbackAudioIdx)
                        exo.prepare()
                        exo.play()
                        return
                    }
                }

                val (category, friendly) = classifyAndTranslatePlayerError(error)
                lastErrorCategory = category
                lastErrorMessage = friendly
                playbackStateLabel = "ERROR"
                onStatusChange("ERROR", 0, friendly)
                refreshTelemetryOnMainThread()
            }
        })

        playerView.player = exo
        // 影院级清晰字幕样式：白字 + 半透明深底 + 柔和黑描边，兼顾明亮与暗场画面可读性
        playerView.subtitleView?.apply {
            setApplyEmbeddedStyles(false)
            setStyle(
                CaptionStyleCompat(
                    Color.WHITE,
                    Color.parseColor("#88000000"),
                    Color.TRANSPARENT,
                    CaptionStyleCompat.EDGE_TYPE_OUTLINE,
                    Color.BLACK,
                    Typeface.DEFAULT_BOLD
                )
            )
            setFractionalTextSize(0.055f)
            setBottomPaddingFraction(0.06f)
        }

        val builder = MediaItem.Builder().setUri(Uri.parse(url))
        if (isHlsStream) {
            builder.setMimeType(MimeTypes.APPLICATION_M3U8)
        }
        // 只要桌面端下发了非空外挂字幕 URL（原画直推或 DirectStream 偏移 WebVTT），均安全挂载并剥离 query 判定后缀
        if (!subUrl.isNullOrBlank()) {
            val cleanSubUrl = subUrl.substringBefore('?')
            val mime = when {
                cleanSubUrl.endsWith(".vtt", ignoreCase = true) -> MimeTypes.TEXT_VTT
                cleanSubUrl.endsWith(".ass", ignoreCase = true) ||
                    cleanSubUrl.endsWith(".ssa", ignoreCase = true) -> MimeTypes.TEXT_SSA
                else -> MimeTypes.APPLICATION_SUBRIP
            }
            val subCfg = MediaItem.SubtitleConfiguration.Builder(Uri.parse(subUrl))
                .setMimeType(mime)
                .setLanguage("zh")
                .setLabel(TvI18n.externalSubtitleLabel())
                .setSelectionFlags(C.SELECTION_FLAG_DEFAULT)
                .build()
            builder.setSubtitleConfigurations(listOf(subCfg))
        }

        val item = builder.build()
        if (startMs > 0L) {
            exo.setMediaItem(item, startMs)
        } else {
            exo.setMediaItem(item)
        }
        exo.prepare()
        exo.playWhenReady = true
        player = exo
        refreshTelemetryOnMainThread()
        mainHandler.removeCallbacks(snapshotTicker)
        mainHandler.postDelayed(snapshotTicker, 500L)
        Log.i(TAG, "Media3 播放已启动 url=$url hls=$isHlsStream ram=${totalRamMb}MB ffmpegExt=$ffmpegAudioAvailable")
    }

    private fun isAudioDecoderError(error: PlaybackException): Boolean {
        val msg = (error.message ?: "") + " " + (error.cause?.message ?: "")
        return error.errorCode == PlaybackException.ERROR_CODE_AUDIO_TRACK_INIT_FAILED ||
            error.errorCode == PlaybackException.ERROR_CODE_AUDIO_TRACK_WRITE_FAILED ||
            ((error.errorCode == PlaybackException.ERROR_CODE_DECODER_INIT_FAILED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED) &&
                msg.contains("audio", ignoreCase = true))
    }

    private fun findSupportedAudioTrackIndex(exo: ExoPlayer): Int? {
        var idx = 0
        for (group in exo.currentTracks.groups) {
            if (group.type != C.TRACK_TYPE_AUDIO) continue
            for (i in 0 until group.length) {
                if (group.isTrackSupported(i) && !group.isTrackSelected(i)) {
                    return idx
                }
                idx++
            }
        }
        return null
    }

    private fun findHttpStatusCause(err: Throwable?): HttpDataSource.InvalidResponseCodeException? {
        var cur = err
        var depth = 0
        while (cur != null && depth < 8) {
            if (cur is HttpDataSource.InvalidResponseCodeException) return cur
            cur = cur.cause
            depth++
        }
        return null
    }

    private fun isTcpConnectFailure(error: PlaybackException): Boolean {
        if (error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED) {
            return true
        }
        if (error.errorCode != PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT) {
            return false
        }
        var cur: Throwable? = error
        var depth = 0
        while (cur != null && depth < 8) {
            if (cur is java.net.ConnectException || cur is java.net.NoRouteToHostException) {
                return true
            }
            val msg = cur.message?.lowercase().orEmpty()
            if (msg.contains("connect timed out") ||
                msg.contains("failed to connect") ||
                msg.contains("connection refused") ||
                msg.contains("ehostunreach") ||
                msg.contains("enetunreach")
            ) {
                return true
            }
            cur = cur.cause
            depth++
        }
        return false
    }

    /**
     * 将 Media3 PlaybackException 精细归类为结构化 `player_error_code`（供电脑端 Auto 模式无感自愈状态机决策）
     * 与上下文感知的用户友好提示（彻底根治将电脑防火墙拦截误报为 60GB 原盘带宽不足）
     */
    private fun classifyAndTranslatePlayerError(error: PlaybackException): Pair<String, String> {
        val raw = (error.message ?: "") + " " + (error.cause?.message ?: "")
        val lower = raw.lowercase()
        val httpStatusErr = findHttpStatusCause(error)
        return when {
            httpStatusErr != null ->
                "transcode_failed" to TvI18n.playerErrorHttpStatus(
                    httpStatusErr.responseCode,
                    isTranscodeStream
                )
            lower.contains("oom") || lower.contains("outofmemory") ->
                "video_or_container_unsupported" to TvI18n.playerErrorOom(isTranscodeStream)
            isAudioDecoderError(error) ->
                "audio_unsupported" to TvI18n.playerErrorAudioUnsupported()
            error.errorCode == PlaybackException.ERROR_CODE_DECODER_INIT_FAILED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FAILED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FORMAT_EXCEEDS_CAPABILITIES ->
                "video_or_container_unsupported" to TvI18n.playerErrorVideoUnsupported(
                    isTranscodeStream
                )
            error.errorCode == PlaybackException.ERROR_CODE_PARSING_CONTAINER_UNSUPPORTED ||
                error.errorCode == PlaybackException.ERROR_CODE_PARSING_CONTAINER_MALFORMED ||
                error.errorCode == PlaybackException.ERROR_CODE_PARSING_MANIFEST_UNSUPPORTED ||
                error.errorCode == PlaybackException.ERROR_CODE_PARSING_MANIFEST_MALFORMED ->
                "video_or_container_unsupported" to TvI18n.playerErrorContainer(isTranscodeStream)
            isTcpConnectFailure(error) ->
                "network_blocked" to TvI18n.playerErrorConnectBlocked()
            error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT ||
                error.errorCode == PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE ||
                error.errorCode == PlaybackException.ERROR_CODE_IO_UNSPECIFIED ->
                "other" to TvI18n.playerErrorStreamInterrupted(isTranscodeStream)
            else ->
                "other" to TvI18n.playerErrorGeneric(error.errorCodeName, isTranscodeStream)
        }
    }

    fun handleCommand(action: String, value: String?) {
        val exo = player ?: return
        when (action.lowercase()) {
            "play" -> exo.play()
            "pause" -> exo.pause()
            "toggle" -> if (exo.isPlaying) exo.pause() else exo.play()
            "seek" -> {
                val sec = value?.toDoubleOrNull() ?: return
                exo.seekTo((sec * 1000.0).toLong().coerceAtLeast(0L))
            }
            "volume" -> {
                val v = (value?.toFloatOrNull() ?: 50f).coerceIn(0f, 100f) / 100f
                exo.volume = v
            }
            "speed" -> {
                val spd = (value?.toFloatOrNull() ?: 1.0f).coerceIn(0.5f, 2.5f)
                exo.setPlaybackSpeed(spd)
            }
            "audio_track" -> selectTrackByIndex(C.TRACK_TYPE_AUDIO, value?.toIntOrNull() ?: 0)
            "sub_track" -> {
                val idx = value?.toIntOrNull() ?: -1
                if (idx < 0) {
                    pendingSubTrackIndex = null
                    exo.trackSelectionParameters = exo.trackSelectionParameters
                        .buildUpon()
                        .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                        .build()
                } else {
                    if (selectTrackByIndex(C.TRACK_TYPE_TEXT, idx)) {
                        pendingSubTrackIndex = null
                    } else {
                        // BUFFERING 阶段轨道表尚未就绪时暂存，待 onTracksChanged 到达立即补应用
                        pendingSubTrackIndex = idx
                    }
                }
            }
        }
        refreshTelemetryOnMainThread()
    }

    private fun selectTrackByIndex(trackType: Int, targetIndex: Int): Boolean {
        val exo = player ?: return false
        var cursor = 0
        for (group in exo.currentTracks.groups) {
            if (group.type != trackType) continue
            for (i in 0 until group.length) {
                if (cursor == targetIndex) {
                    exo.trackSelectionParameters = exo.trackSelectionParameters
                        .buildUpon()
                        .setTrackTypeDisabled(trackType, false)
                        .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, i))
                        .build()
                    return true
                }
                cursor++
            }
        }
        return false
    }

    /** 仅在主线程调用：采集 ExoPlayer 最新状态序列化为不可变快照字符串 */
    private fun refreshTelemetryOnMainThread() {
        val exo = player
        val audioArr = JSONArray()
        val subArr = JSONArray()
        if (exo != null) {
            var aIdx = 0
            var sIdx = 0
            for (group in exo.currentTracks.groups) {
                for (i in 0 until group.length) {
                    val fmt = group.getTrackFormat(i)
                    val label = fmt.label ?: fmt.language ?: fmt.sampleMimeType ?: "Track"
                    if (group.type == C.TRACK_TYPE_AUDIO) {
                        audioArr.put(JSONObject().apply {
                            put("index", aIdx++)
                            put("label", label)
                            put("selected", group.isTrackSelected(i))
                            put("supported", group.isTrackSupported(i))
                        })
                    } else if (group.type == C.TRACK_TYPE_TEXT) {
                        subArr.put(JSONObject().apply {
                            put("index", sIdx++)
                            put("label", label)
                            put("selected", group.isTrackSelected(i))
                        })
                    }
                }
            }
        }

        val obj = JSONObject().apply {
            put("media_seq", currentMediaSeq)
            put("position_ms", exo?.currentPosition ?: initialStartMs)
            put("duration_ms", (exo?.duration ?: 0L).coerceAtLeast(0L))
            put("playing", exo?.isPlaying == true)
            put("playback_state", playbackStateLabel)
            put("buffered_pct", exo?.bufferedPercentage?.coerceIn(0, 100) ?: 0)
            if (lastErrorMessage != null) {
                put("player_error", lastErrorMessage)
            }
            if (lastErrorCategory != null) {
                put("player_error_code", lastErrorCategory)
            }
            put("audio_tracks", audioArr)
            put("sub_tracks", subArr)
        }
        telemetrySnapshot = obj.toString()
    }

    /** 供后台遥测线程任意时刻安全无锁读取（绝不跨线程触碰 ExoPlayer） */
    fun buildTelemetryPayload(): JSONObject {
        return runCatching { JSONObject(telemetrySnapshot) }.getOrElse { JSONObject() }
    }

    fun seekRelativeMs(deltaMs: Long) {
        val exo = player ?: return
        exo.seekTo((exo.currentPosition + deltaMs).coerceAtLeast(0L))
        refreshTelemetryOnMainThread()
    }

    fun stop() {
        mainHandler.removeCallbacks(snapshotTicker)
        player?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        player = null
        isTranscodeStream = false
        isHlsStream = false
        currentMediaSeq = 0L
        initialStartMs = 0L
        pendingSubTrackIndex = null
        playbackStateLabel = "IDLE"
        lastErrorMessage = null
        lastErrorCategory = null
        telemetrySnapshot = emptyTelemetryJson()
    }

    companion object {
        private const val TAG = "HeyoSyncMedia3"

        private fun emptyTelemetryJson(): String = JSONObject().apply {
            put("media_seq", 0L)
            put("position_ms", 0L)
            put("duration_ms", 0L)
            put("playing", false)
            put("playback_state", "IDLE")
            put("buffered_pct", 0)
            put("audio_tracks", JSONArray())
            put("sub_tracks", JSONArray())
        }.toString()
    }
}
