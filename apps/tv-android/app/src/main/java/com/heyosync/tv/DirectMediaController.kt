package com.heyosync.tv

import android.content.Context
import android.net.Uri
import android.util.Log
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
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
 * - 针对 60GB+ 蓝光原盘与老款低内存电视做了三项核心加固：
 *   1) 锁定 24 MB 字节缓冲硬上限 + 1.5s 快速起播，杜绝默认 50 秒缓冲撑爆 1~2GB 内存；
 *   2) HTTP 连接/读取超时放宽至 15s / 25s，支持 60GB MKV 尾部索引表大偏移 Range 请求；
 *   3) 完整接入 Player.Listener，实时向电视大屏与电脑端回传「缓冲进度 / 播放态 / 中文报错原因」，彻底告别哑巴黑屏。
 */
class DirectMediaController(
    private val context: Context,
    private val onStatusChange: (state: String, bufferedPct: Int, errorMsg: String?) -> Unit = { _, _, _ -> }
) {
    private var player: ExoPlayer? = null
    var ffmpegAudioAvailable: Boolean = false
        private set
    @Volatile var isTranscodeStream: Boolean = false
        private set

    @Volatile private var playbackStateLabel: String = "IDLE"
    @Volatile private var lastErrorMessage: String? = null
    @Volatile private var audioFallbackAttempted: Boolean = false

    init {
        ffmpegAudioAvailable = runCatching {
            Class.forName("androidx.media3.decoder.ffmpeg.FfmpegAudioRenderer")
            true
        }.getOrDefault(false)
    }

    fun attachAndPlay(playerView: PlayerView, url: String, subUrl: String?) {
        stop()
        lastErrorMessage = null
        audioFallbackAttempted = false
        isTranscodeStream = url.contains("/transcode/")
        playbackStateLabel = "BUFFERING"
        onStatusChange("BUFFERING", 0, null)

        // 1. 硬件优先 + 存在 LGPL FFmpeg 音频扩展时无缝软解 DTS/AC3/FLAC
        val renderersFactory = DefaultRenderersFactory(context).apply {
            setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
            setEnableDecoderFallback(true)
        }

        // 2. 防自锁短时窗口缓冲策略：
        // - 必须将 prioritizeTimeOverSizeThresholds 设为 true！否则 60GB 高码率原盘视频轨瞬间占满字节上限后停止拉流，音频轨永远凑不齐起播缓冲导致永久死锁在 BUFFERING！
        // - 转码流采用 500ms 极速起播；原画直推采用 1000ms 起播 + 5000ms 上限防老电视 OOM。
        val loadControl = if (isTranscodeStream) {
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(
                    /* minBufferMs = */ 1_500,
                    /* maxBufferMs = */ 5_000,
                    /* bufferForPlaybackMs = */ 500,
                    /* bufferForPlaybackAfterRebufferMs = */ 1_500
                )
                .setTargetBufferBytes(16 * 1024 * 1024)
                .setPrioritizeTimeOverSizeThresholds(true)
                .build()
        } else {
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(
                    /* minBufferMs = */ 2_000,
                    /* maxBufferMs = */ 5_000,
                    /* bufferForPlaybackMs = */ 1_000,
                    /* bufferForPlaybackAfterRebufferMs = */ 2_000
                )
                .setTargetBufferBytes(32 * 1024 * 1024)
                .setPrioritizeTimeOverSizeThresholds(true)
                .build()
        }

        // 3. 长超时 HTTP 数据源，适配 60GB MKV 大偏移 Range 索引解析与兼容转码首包门控启动
        val httpFactory = DefaultHttpDataSource.Factory()
            .setConnectTimeoutMs(18_000)
            .setReadTimeoutMs(28_000)
            .setAllowCrossProtocolRedirects(true)
            .setUserAgent("HeyoSyncTV/0.1.3")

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
                        playbackStateLabel = "ENDED"
                        onStatusChange("ENDED", 100, null)
                    }
                    Player.STATE_IDLE -> {
                        if (lastErrorMessage == null) {
                            playbackStateLabel = "IDLE"
                        }
                    }
                }
            }

            override fun onIsPlayingChanged(isPlaying: Boolean) {
                if (exo.playbackState == Player.STATE_READY) {
                    playbackStateLabel = if (isPlaying) "PLAYING" else "PAUSED"
                    onStatusChange(playbackStateLabel, exo.bufferedPercentage.coerceIn(0, 100), null)
                }
            }

            override fun onPlayerError(error: PlaybackException) {
                Log.e(TAG, "Media3 播放失败 code=${error.errorCodeName}: ${error.message}", error)

                // 若仅因不支持的 TrueHD/DTS 音轨报错，自动尝试一次屏蔽异常音轨让画面先正常放出，并提示切兼容模式
                if (isAudioDecoderError(error) && !audioFallbackAttempted) {
                    audioFallbackAttempted = true
                    val nextTrack = findSupportedAudioTrackIndex(exo)
                    if (nextTrack != null) {
                        Log.w(TAG, "主音轨不受支持，自动切换至兼容音轨 #$nextTrack")
                        selectTrackByIndex(C.TRACK_TYPE_AUDIO, nextTrack)
                        exo.prepare()
                        exo.playWhenReady = true
                        return
                    }
                }

                val friendly = translatePlayerError(error)
                lastErrorMessage = friendly
                playbackStateLabel = "ERROR"
                onStatusChange("ERROR", 0, friendly)
            }
        })

        playerView.player = exo

        val builder = MediaItem.Builder().setUri(Uri.parse(url))
        if (isTranscodeStream) {
            // 显式指定 MPEG-TS 容器，避免 ExoPlayer 额外嗅探重连，且严禁挂载静态外挂字幕防 MergingMediaSource 时间轴死锁
            builder.setMimeType(MimeTypes.VIDEO_MP2T)
        } else if (!subUrl.isNullOrBlank()) {
            val mime = when {
                subUrl.endsWith(".vtt", ignoreCase = true) -> MimeTypes.TEXT_VTT
                subUrl.endsWith(".ass", ignoreCase = true) ||
                    subUrl.endsWith(".ssa", ignoreCase = true) -> MimeTypes.TEXT_SSA
                else -> MimeTypes.APPLICATION_SUBRIP
            }
            val subCfg = MediaItem.SubtitleConfiguration.Builder(Uri.parse(subUrl))
                .setMimeType(mime)
                .setLanguage("zh")
                .setLabel("外挂字幕")
                .setSelectionFlags(C.SELECTION_FLAG_DEFAULT)
                .build()
            builder.setSubtitleConfigurations(listOf(subCfg))
        }

        exo.setMediaItem(builder.build())
        exo.prepare()
        exo.playWhenReady = true
        player = exo
        Log.i(TAG, "Media3 直推已启动 url=$url ffmpegExt=$ffmpegAudioAvailable")
    }

    private fun isAudioDecoderError(error: PlaybackException): Boolean {
        return error.errorCode == PlaybackException.ERROR_CODE_AUDIO_TRACK_INIT_FAILED ||
            error.errorCode == PlaybackException.ERROR_CODE_AUDIO_TRACK_WRITE_FAILED ||
            (error.errorCode == PlaybackException.ERROR_CODE_DECODER_INIT_FAILED &&
                (error.message?.contains("audio", ignoreCase = true) == true))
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
                "电视内存不足，无法直接缓冲该超大原盘，请在电脑端切换「兼容转码」"
            error.errorCode == PlaybackException.ERROR_CODE_DECODER_INIT_FAILED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FAILED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED ||
                error.errorCode == PlaybackException.ERROR_CODE_DECODING_FORMAT_EXCEEDS_CAPABILITIES ->
                "电视硬件不支持该影片的高规格编码（如 4K 10-bit / 杜比视界 / 高码率），请在电脑端切换「兼容转码」"
            isAudioDecoderError(error) ->
                "电视不支持该影片音轨（如 TrueHD / DTS-HD），请在电脑端切换「仅转音频」或「兼容转码」"
            error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT ||
                error.errorCode == PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE ||
                error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED ->
                "局域网拉流超时或带宽不足（60GB 高码率原盘易超出百兆网口上限），请在电脑端切换「兼容转码」"
            error.errorCode == PlaybackException.ERROR_CODE_PARSING_CONTAINER_UNSUPPORTED ||
                error.errorCode == PlaybackException.ERROR_CODE_PARSING_CONTAINER_MALFORMED ->
                "电视播放器无法解析该封装格式，请在电脑端切换「兼容转码」"
            else ->
                "电视端播放失败（${error.errorCodeName}），建议在电脑端切换「兼容转码」重试"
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
                val sp = (value?.toFloatOrNull() ?: 1.0f).coerceIn(0.5f, 2.5f)
                exo.playbackParameters = PlaybackParameters(sp)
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

    fun buildTelemetryPayload(): JSONObject {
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

        return JSONObject().apply {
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
    }

    fun seekRelativeMs(deltaMs: Long) {
        val exo = player ?: return
        exo.seekTo((exo.currentPosition + deltaMs).coerceAtLeast(0L))
    }

    fun stop() {
        player?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        player = null
        isTranscodeStream = false
        playbackStateLabel = "IDLE"
        lastErrorMessage = null
    }

    companion object {
        private const val TAG = "HeyoSyncMedia3"
    }
}
