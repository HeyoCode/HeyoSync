package com.heyosync.tv

import android.content.Context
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
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.ui.PlayerView
import org.json.JSONArray
import org.json.JSONObject

/**
 * 本地高清影片直推控制器（基于 Jetpack Media3 ExoPlayer）：
 * 1) 时间优先短窗口缓冲（转码 16MB/500ms 起播，原画 32MB/1000ms 起播 + prioritizeTimeOverSizeThresholds 防死锁）；
 * 2) HTTP 连接/读取超时 18s / 28s，适配 60GB MKV 大偏移 Range 索引解析与首包门控；
 * 3) 所有 ExoPlayer 访问严格固定在主线程，通过主线程定时快照 @Volatile telemetrySnapshot 无锁供后台遥测线程读取，彻底杜绝跨线程 IllegalStateException。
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

    @Volatile private var playbackStateLabel: String = "IDLE"
    @Volatile private var lastErrorMessage: String? = null
    @Volatile private var audioFallbackAttempted: Boolean = false
    @Volatile private var currentMediaSeq: Long = 0L
    @Volatile private var telemetrySnapshot: String = emptyTelemetryJson()

    private val appVer: String by lazy {
        runCatching {
            context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: "0.1.7"
        }.getOrDefault("0.1.7")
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

    fun attachAndPlay(playerView: PlayerView, url: String, subUrl: String?, mediaSeq: Long = 0L) {
        stop()
        currentMediaSeq = mediaSeq
        lastErrorMessage = null
        audioFallbackAttempted = false
        isTranscodeStream = url.contains("/transcode/")
        playbackStateLabel = "BUFFERING"
        // 在 ExoPlayer 初始化耗时窗口内立即刷新快照（带最新 media_seq 与 BUFFERING），杜绝后台线程发出旧 IDLE 假“播放中”
        refreshTelemetryOnMainThread()
        onStatusChange("BUFFERING", 0, null)

        val renderersFactory = DefaultRenderersFactory(context).apply {
            setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
            setEnableDecoderFallback(true)
        }

        val loadControl = if (isTranscodeStream) {
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(1_500, 5_000, 500, 1_500)
                .setTargetBufferBytes(16 * 1024 * 1024)
                .setPrioritizeTimeOverSizeThresholds(true)
                .build()
        } else {
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(2_000, 5_000, 1_000, 2_000)
                .setTargetBufferBytes(32 * 1024 * 1024)
                .setPrioritizeTimeOverSizeThresholds(true)
                .build()
        }

        val httpFactory = DefaultHttpDataSource.Factory()
            .setConnectTimeoutMs(18_000)
            .setReadTimeoutMs(28_000)
            .setAllowCrossProtocolRedirects(true)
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

                val friendly = translatePlayerError(error)
                lastErrorMessage = friendly
                playbackStateLabel = "ERROR"
                onStatusChange("ERROR", 0, friendly)
                refreshTelemetryOnMainThread()
            }
        })

        playerView.player = exo

        val builder = MediaItem.Builder().setUri(Uri.parse(url))
        if (!isTranscodeStream && !subUrl.isNullOrBlank()) {
            val mime = when {
                subUrl.endsWith(".vtt", ignoreCase = true) -> MimeTypes.TEXT_VTT
                subUrl.endsWith(".ass", ignoreCase = true) ||
                    subUrl.endsWith(".ssa", ignoreCase = true) -> MimeTypes.TEXT_SSA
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

        exo.setMediaItem(builder.build())
        exo.prepare()
        exo.playWhenReady = true
        player = exo
        refreshTelemetryOnMainThread()
        mainHandler.removeCallbacks(snapshotTicker)
        mainHandler.postDelayed(snapshotTicker, 500L)
        Log.i(TAG, "Media3 直推已启动 url=$url ffmpegExt=$ffmpegAudioAvailable")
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

    private fun translatePlayerError(error: PlaybackException): String {
        val raw = (error.message ?: "") + " " + (error.cause?.message ?: "")
        val lower = raw.lowercase()
        return when {
            lower.contains("oom") || lower.contains("outofmemory") ->
                TvI18n.playerErrorOom()
            isAudioDecoderError(error) ->
                TvI18n.playerErrorAudioUnsupported()
            error.errorCode == PlaybackException.ERROR_CODE_DECODER_INIT_FAILED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FAILED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FORMAT_EXCEEDS_CAPABILITIES ->
                TvI18n.playerErrorVideoUnsupported()
            error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT ||
                error.errorCode == PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE ||
                error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED ->
                TvI18n.playerErrorNetwork()
            error.errorCode == PlaybackException.ERROR_CODE_PARSING_CONTAINER_UNSUPPORTED ||
                error.errorCode == PlaybackException.ERROR_CODE_PARSING_CONTAINER_MALFORMED ->
                TvI18n.playerErrorContainer()
            else ->
                TvI18n.playerErrorGeneric(error.errorCodeName)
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
            "audio_track" -> selectTrackByIndex(C.TRACK_TYPE_AUDIO, value?.toIntOrNull() ?: 0)
            "sub_track" -> {
                val idx = value?.toIntOrNull() ?: -1
                if (idx < 0) {
                    exo.trackSelectionParameters = exo.trackSelectionParameters
                        .buildUpon()
                        .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                        .build()
                } else {
                    selectTrackByIndex(C.TRACK_TYPE_TEXT, idx)
                }
            }
        }
        refreshTelemetryOnMainThread()
    }

    private fun selectTrackByIndex(trackType: Int, targetIndex: Int) {
        val exo = player ?: return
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
                    return
                }
                cursor++
            }
        }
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
            put("position_ms", exo?.currentPosition ?: 0L)
            put("duration_ms", (exo?.duration ?: 0L).coerceAtLeast(0L))
            put("playing", exo?.isPlaying == true)
            put("playback_state", playbackStateLabel)
            put("buffered_pct", exo?.bufferedPercentage?.coerceIn(0, 100) ?: 0)
            if (lastErrorMessage != null) {
                put("player_error", lastErrorMessage)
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
        currentMediaSeq = 0L
        playbackStateLabel = "IDLE"
        lastErrorMessage = null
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
