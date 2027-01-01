package com.heyosync.tv

import android.app.Activity
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.media.MediaFormat
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.KeyEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.media3.ui.PlayerView
import org.json.JSONObject

/**
 * HeyoSync TV 纯前台单 Activity 主入口：
 * - 零后台常驻服务、无悬浮窗抢屏权限，退后台自动停播、退出即释放全部内存；
 * - 所有解码器与播放器生命周期严格收敛在主线程串行编排，校验 Surface.isValid，支持硬解异常自动重建自愈；
 * - 支持 50~150ms 超低延迟原生 2K/4K 实时投屏与 60GB 4K MKV 原画直推 + 跟随电脑语言热切换。
 */
class MainActivity : Activity(), StreamServer.Listener {

    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var trustStore: TrustStore
    private lateinit var discovery: DiscoveryBroadcaster
    private lateinit var mediaController: DirectMediaController
    private lateinit var videoDecoder: LowLatencyVideoDecoder
    private val audioPlayer = LowLatencyAudioPlayer()
    private var streamServer: StreamServer? = null

    private lateinit var standbyLayer: LinearLayout
    private lateinit var statusLine: TextView
    private lateinit var ipLine: TextView
    private lateinit var pinBtn: Button
    private lateinit var bootBtn: Button
    private lateinit var clearTrustBtn: Button

    private lateinit var surfaceView: SurfaceView
    private lateinit var blackCurtain: LinearLayout
    private lateinit var curtainTitle: TextView
    private lateinit var curtainSubtitle: TextView
    private lateinit var playerView: PlayerView
    private lateinit var mediaStatusOverlay: LinearLayout
    private lateinit var mediaStatusTitle: TextView
    private lateinit var mediaStatusDetail: TextView
    private lateinit var hudOverlay: LinearLayout
    private lateinit var hudTitle: TextView
    private lateinit var hudHint: TextView

    private lateinit var pinOverlay: LinearLayout
    private lateinit var pinClientText: TextView
    private lateinit var pinCodeText: TextView
    private lateinit var pinAllowBtn: Button
    private lateinit var pinRejectBtn: Button

    private class ActiveLiveSpec(
        val width: Int,
        val height: Int,
        val fps: Int,
        val videoCodec: String,
        val audioCodec: String,
        val sampleRate: Int,
        val channels: Int,
        val vps: ByteArray?,
        val sps: ByteArray?,
        val pps: ByteArray?
    )

    @Volatile private var surfaceReady = false
    @Volatile private var inMediaMode = false
    @Volatile private var inLiveMode = false
    @Volatile private var privacyMasked = false
    @Volatile private var activeLiveSpec: ActiveLiveSpec? = null
    @Volatile private var connectedClientName: String? = null
    @Volatile private var pendingPinClientName: String? = null
    @Volatile private var lastMediaState: String? = null
    @Volatile private var lastMediaPct: Int = 0
    @Volatile private var lastMediaErr: String? = null
    private var decoderRecoveryAttempts: Int = 0
    private var firstFrameGuardCount: Int = 0
    private var pendingApproveAction: (() -> Unit)? = null
    private var pendingRejectAction: (() -> Unit)? = null

    private val hideHudRunnable = Runnable {
        hudOverlay.visibility = View.GONE
    }

    /** 首帧出图守护：若 SurfaceView 异步创建或首帧竞态丢弃了预热 IDR，400ms 后自动补发 STREAM_READY（最多 3 次） */
    private val firstFrameGuardRunnable = object : Runnable {
        override fun run() {
            if (isFinishing || isDestroyed || !inLiveMode || !surfaceReady) return
            if (videoDecoder.hasRenderedFirstFrame) {
                firstFrameGuardCount = 0
                return
            }
            if (firstFrameGuardCount < 3) {
                firstFrameGuardCount++
                streamServer?.notifyStreamReady()
                mainHandler.postDelayed(this, 400L)
            }
        }
    }

    private val standbyIpRefreshRunnable = object : Runnable {
        override fun run() {
            if (!isFinishing && !isDestroyed && !inLiveMode && !inMediaMode) {
                refreshStandbyLabels()
            }
            mainHandler.postDelayed(this, 5000L)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        TvI18n.init(this)

        trustStore = TrustStore(this)
        discovery = DiscoveryBroadcaster(this)
        videoDecoder = LowLatencyVideoDecoder {
            // 硬件解码器运行期异常限流自愈：第 1 次重建硬解、第 2 次降级系统软解，超过上限停止避免无限风暴，且不打断 AudioTrack
            mainHandler.post {
                if (isFinishing || isDestroyed) return@post
                val spec = activeLiveSpec
                if (inLiveMode && spec != null && surfaceReady && decoderRecoveryAttempts < 2) {
                    decoderRecoveryAttempts++
                    val useSw = decoderRecoveryAttempts >= 2
                    startLiveDecodersOnMainThread(
                        spec,
                        preferSoftware = useSw,
                        restartAudio = false
                    )
                }
            }
        }
        mediaController = DirectMediaController(this) { state, pct, errMsg ->
            mainHandler.post {
                if (isFinishing || isDestroyed) return@post
                lastMediaState = state
                lastMediaPct = pct
                lastMediaErr = errMsg
                if (!inMediaMode) return@post
                when (state) {
                    "BUFFERING" -> {
                        mediaStatusTitle.text = TvI18n.bufferingTitle(pct)
                        mediaStatusDetail.text = TvI18n.bufferingDetail()
                        mediaStatusOverlay.visibility = View.VISIBLE
                        mediaStatusOverlay.bringToFront()
                    }
                    "ERROR" -> {
                        mediaStatusTitle.text = TvI18n.mediaErrorTitle()
                        mediaStatusDetail.text = errMsg ?: TvI18n.mediaErrorFallback()
                        mediaStatusOverlay.visibility = View.VISIBLE
                        mediaStatusOverlay.bringToFront()
                    }
                    else -> {
                        mediaStatusOverlay.visibility = View.GONE
                    }
                }
            }
        }

        setContentView(buildTvUi())
        applyLanguage()
        mainHandler.postDelayed(standbyIpRefreshRunnable, 5000L)

        discovery.start()
        streamServer = StreamServer(
            context = this,
            trustStore = trustStore,
            deviceName = discovery.deviceDisplayName,
            appVersionName = discovery.appVersionName,
            appVersionCode = discovery.appVersionCode,
            ffmpegAudioAvailable = mediaController.ffmpegAudioAvailable,
            videoDecoder = videoDecoder,
            listener = this
        ).also { it.start() }
    }

    override fun onStop() {
        super.onStop()
        // 严守“纯前台零后台驻留”原则：用户按 Home 键或切走输入源时通知电脑端并停止媒体拉流解码
        if (inMediaMode || inLiveMode) {
            streamServer?.notifyClientStopped()
            stopActivePlaybackOnMainThread()
        }
    }

    override fun onDestroy() {
        mainHandler.removeCallbacksAndMessages(null)
        streamServer?.stop()
        videoDecoder.stop()
        audioPlayer.stop()
        mediaController.stop()
        discovery.stop()
        super.onDestroy()
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (pinOverlay.visibility == View.VISIBLE && keyCode == KeyEvent.KEYCODE_BACK) {
            pendingRejectAction?.invoke()
            return true
        }
        if (inLiveMode && keyCode == KeyEvent.KEYCODE_BACK) {
            streamServer?.notifyClientStopped()
            stopActivePlaybackOnMainThread()
            return true
        }
        if (inMediaMode) {
            when (keyCode) {
                KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> {
                    mediaController.handleCommand("toggle", null)
                    showHudTemporarily()
                    return true
                }
                KeyEvent.KEYCODE_DPAD_LEFT -> {
                    if (mediaController.isLegacyTsTranscodeStream) {
                        streamServer?.requestRemoteSeek(-15)
                    } else {
                        mediaController.seekRelativeMs(-15_000L)
                    }
                    showHudTemporarily()
                    return true
                }
                KeyEvent.KEYCODE_DPAD_RIGHT -> {
                    if (mediaController.isLegacyTsTranscodeStream) {
                        streamServer?.requestRemoteSeek(15)
                    } else {
                        mediaController.seekRelativeMs(15_000L)
                    }
                    showHudTemporarily()
                    return true
                }
                KeyEvent.KEYCODE_BACK -> {
                    streamServer?.notifyClientStopped()
                    stopActivePlaybackOnMainThread()
                    return true
                }
            }
        }
        return super.onKeyDown(keyCode, event)
    }

    private fun buildTvUi(): View {
        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.parseColor("#0B0E14"))
        }

        surfaceView = SurfaceView(this).apply {
            visibility = View.GONE
            holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {
                    surfaceReady = true
                    val spec = activeLiveSpec
                    if (inLiveMode && spec != null) {
                        startLiveDecodersOnMainThread(spec)
                    }
                }

                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}
                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    surfaceReady = false
                    videoDecoder.stop()
                }
            })
        }
        root.addView(surfaceView, FrameLayout.LayoutParams(-1, -1))

        playerView = PlayerView(this).apply {
            visibility = View.GONE
            useController = false
            setBackgroundColor(Color.BLACK)
        }
        root.addView(playerView, FrameLayout.LayoutParams(-1, -1))

        mediaStatusOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            visibility = View.GONE
            setPadding(dp(42), dp(26), dp(42), dp(26))
            background = GradientDrawable().apply {
                setColor(Color.parseColor("#DD0F172A"))
                cornerRadius = dp(20).toFloat()
                setStroke(dp(1), Color.parseColor("#334155"))
            }
            mediaStatusTitle = TextView(this@MainActivity).apply {
                textSize = 22f
                setTextColor(Color.WHITE)
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
            }
            mediaStatusDetail = TextView(this@MainActivity).apply {
                textSize = 15f
                setTextColor(Color.parseColor("#CBD5E1"))
                gravity = Gravity.CENTER
                setPadding(0, dp(10), 0, 0)
            }
            addView(mediaStatusTitle)
            addView(mediaStatusDetail)
        }
        root.addView(mediaStatusOverlay, FrameLayout.LayoutParams(dp(640), -2, Gravity.CENTER))

        blackCurtain = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.parseColor("#060709"))
            visibility = View.GONE
            curtainTitle = TextView(this@MainActivity).apply {
                text = TvI18n.curtainTitle()
                textSize = 28f
                setTextColor(Color.parseColor("#E2E8F0"))
                typeface = Typeface.DEFAULT_BOLD
            }
            curtainSubtitle = TextView(this@MainActivity).apply {
                text = TvI18n.curtainSubtitle()
                textSize = 16f
                setTextColor(Color.parseColor("#64748B"))
                setPadding(0, dp(10), 0, 0)
            }
            addView(curtainTitle)
            addView(curtainSubtitle)
        }
        root.addView(blackCurtain, FrameLayout.LayoutParams(-1, -1))

        hudOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding(dp(36), dp(18), dp(36), dp(22))
            background = GradientDrawable().apply {
                setColor(Color.parseColor("#CC0F172A"))
                cornerRadius = dp(18).toFloat()
            }
            hudTitle = TextView(this@MainActivity).apply {
                textSize = 20f
                setTextColor(Color.WHITE)
                typeface = Typeface.DEFAULT_BOLD
            }
            hudHint = TextView(this@MainActivity).apply {
                text = TvI18n.hudHint()
                textSize = 14f
                setTextColor(Color.parseColor("#94A3B8"))
                setPadding(0, dp(6), 0, 0)
            }
            addView(hudTitle)
            addView(hudHint)
        }
        root.addView(
            hudOverlay,
            FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM).apply {
                setMargins(dp(48), 0, dp(48), dp(36))
            }
        )

        standbyLayer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(64), dp(40), dp(64), dp(40))

            addView(TextView(this@MainActivity).apply {
                text = "HeyoSync TV"
                textSize = 36f
                setTextColor(Color.parseColor("#F8FAFC"))
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
            })

            ipLine = TextView(this@MainActivity).apply {
                textSize = 20f
                setTextColor(Color.parseColor("#38BDF8"))
                gravity = Gravity.CENTER
                setPadding(0, dp(14), 0, dp(6))
            }
            addView(ipLine)

            statusLine = TextView(this@MainActivity).apply {
                textSize = 15f
                setTextColor(Color.parseColor("#94A3B8"))
                gravity = Gravity.CENTER
                setPadding(0, 0, 0, dp(28))
            }
            addView(statusLine)

            val btnRow = LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER
            }

            pinBtn = makeTvButton("").apply {
                setOnClickListener {
                    trustStore.requirePinForNewClient = !trustStore.requirePinForNewClient
                    refreshStandbyLabels()
                }
            }
            bootBtn = makeTvButton("").apply {
                setOnClickListener {
                    trustStore.autoStartOnBoot = !trustStore.autoStartOnBoot
                    refreshStandbyLabels()
                }
            }
            clearTrustBtn = makeTvButton("").apply {
                setOnClickListener {
                    trustStore.clearAllTrusted()
                    refreshStandbyLabels()
                }
            }

            btnRow.addView(pinBtn, LinearLayout.LayoutParams(-2, dp(48)).apply { rightMargin = dp(14) })
            btnRow.addView(bootBtn, LinearLayout.LayoutParams(-2, dp(48)).apply { rightMargin = dp(14) })
            btnRow.addView(clearTrustBtn, LinearLayout.LayoutParams(-2, dp(48)))
            addView(btnRow)
        }
        root.addView(standbyLayer, FrameLayout.LayoutParams(-1, -1))

        pinOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.parseColor("#E6060709"))
            visibility = View.GONE
            setPadding(dp(48), dp(48), dp(48), dp(48))

            val card = LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER
                setPadding(dp(40), dp(32), dp(40), dp(32))
                background = GradientDrawable().apply {
                    setColor(Color.parseColor("#181B21"))
                    cornerRadius = dp(24).toFloat()
                    setStroke(dp(1), Color.parseColor("#38BDF8"))
                }

                pinClientText = TextView(this@MainActivity).apply {
                    textSize = 20f
                    setTextColor(Color.WHITE)
                    gravity = Gravity.CENTER
                }
                pinCodeText = TextView(this@MainActivity).apply {
                    textSize = 48f
                    setTextColor(Color.parseColor("#38BDF8"))
                    typeface = Typeface.MONOSPACE
                    letterSpacing = 0.25f
                    gravity = Gravity.CENTER
                    setPadding(0, dp(14), 0, dp(16))
                }

                val row = LinearLayout(this@MainActivity).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER
                }
                pinAllowBtn = makeTvButton(TvI18n.pinAllow(), primary = true).apply {
                    setOnClickListener { pendingApproveAction?.invoke() }
                }
                pinRejectBtn = makeTvButton(TvI18n.pinReject()).apply {
                    setOnClickListener { pendingRejectAction?.invoke() }
                }
                row.addView(pinAllowBtn, LinearLayout.LayoutParams(-2, dp(48)).apply { rightMargin = dp(16) })
                row.addView(pinRejectBtn, LinearLayout.LayoutParams(-2, dp(48)))

                addView(pinClientText)
                addView(pinCodeText)
                addView(row)
            }
            addView(card, LinearLayout.LayoutParams(dp(500), -2))
        }
        root.addView(pinOverlay, FrameLayout.LayoutParams(-1, -1))

        return root
    }

    private fun makeTvButton(label: String, primary: Boolean = false): Button {
        return Button(this).apply {
            text = label
            isAllCaps = false
            textSize = 14.5f
            setTextColor(if (primary) Color.WHITE else Color.parseColor("#E2E8F0"))
            setPadding(dp(20), 0, dp(20), 0)
            isFocusable = true
            isFocusableInTouchMode = true
            background = GradientDrawable().apply {
                setColor(Color.parseColor(if (primary) "#0071E3" else "#1E293B"))
                cornerRadius = dp(999).toFloat()
            }
            setOnFocusChangeListener { v, hasFocus ->
                (v.background as? GradientDrawable)?.setStroke(
                    if (hasFocus) dp(2) else 0,
                    Color.parseColor("#38BDF8")
                )
            }
        }
    }

    private fun applyLanguage() {
        curtainTitle.text = TvI18n.curtainTitle()
        curtainSubtitle.text = TvI18n.curtainSubtitle()
        hudHint.text = TvI18n.hudHint()
        pinAllowBtn.text = TvI18n.pinAllow()
        pinRejectBtn.text = TvI18n.pinReject()
        pendingPinClientName?.let {
            pinClientText.text = TvI18n.pinChallengeText(it)
        }
        if (inMediaMode && mediaStatusOverlay.visibility == View.VISIBLE) {
            when (lastMediaState) {
                "BUFFERING" -> {
                    mediaStatusTitle.text = TvI18n.bufferingTitle(lastMediaPct)
                    mediaStatusDetail.text = TvI18n.bufferingDetail()
                }
                "ERROR" -> {
                    mediaStatusTitle.text = TvI18n.mediaErrorTitle()
                    mediaStatusDetail.text = lastMediaErr ?: TvI18n.mediaErrorFallback()
                }
            }
        }
        refreshStandbyLabels()
    }

    private fun refreshStandbyLabels() {
        val ip = DiscoveryBroadcaster.findBestLocalIpv4() ?: TvI18n.noLanConnection()
        ipLine.text = "${discovery.deviceDisplayName}  ·  $ip  ·  v${discovery.appVersionName}"
        val client = connectedClientName
        statusLine.text = if (!client.isNullOrBlank()) {
            TvI18n.connectedStatus(client)
        } else {
            TvI18n.standbyStatus(StreamServer.CONTROL_PORT, mediaController.ffmpegAudioAvailable)
        }
        pinBtn.text = TvI18n.pinBtnLabel(trustStore.requirePinForNewClient)
        bootBtn.text = TvI18n.bootBtnLabel(trustStore.autoStartOnBoot)
        clearTrustBtn.text = TvI18n.clearTrustBtnLabel(trustStore.trustedCount())
    }

    private fun showHudTemporarily() {
        hudOverlay.visibility = View.VISIBLE
        mainHandler.removeCallbacks(hideHudRunnable)
        mainHandler.postDelayed(hideHudRunnable, 4000L)
    }

    private fun startLiveDecodersOnMainThread(
        spec: ActiveLiveSpec,
        preferSoftware: Boolean = false,
        restartAudio: Boolean = true
    ) {
        val surface = surfaceView.holder.surface
        if (!surfaceReady || surface == null || !surface.isValid) return

        val mime = if (spec.videoCodec == "hevc" || spec.videoCodec == "h265") {
            MediaFormat.MIMETYPE_VIDEO_HEVC
        } else {
            MediaFormat.MIMETYPE_VIDEO_AVC
        }
        val isLpcm = spec.audioCodec == "lpcm"

        runCatching { surfaceView.holder.setSizeFromLayout() }
        runCatching {
            videoDecoder.start(
                surface = surface,
                width = spec.width,
                height = spec.height,
                fps = spec.fps,
                codecMime = mime,
                vps = spec.vps,
                sps = spec.sps,
                pps = spec.pps,
                preferSoftware = preferSoftware
            )
        }.onFailure {
            android.util.Log.e("HeyoSyncTV", "启动视频解码器异常: ${it.message}", it)
        }
        if (restartAudio || !audioPlayer.isRunningFor(spec.sampleRate, spec.channels, isLpcm)) {
            runCatching {
                audioPlayer.start(
                    sampleRate = spec.sampleRate,
                    channels = spec.channels,
                    isLpcm = isLpcm,
                    videoPts = { videoDecoder.latestRenderedPtsUs }
                )
                // 严格还原当前 privacyMasked 状态，防止遮罩期间因弹窗/屏保重建 SurfaceView 冲掉静音态
                audioPlayer.setPrivacyMuted(privacyMasked)
            }.onFailure {
                android.util.Log.w("HeyoSyncTV", "启动音频播放器受限（画面继续正常输出）: ${it.message}")
            }
        }
        streamServer?.notifyStreamReady()
        mainHandler.removeCallbacks(firstFrameGuardRunnable)
        firstFrameGuardCount = 0
        mainHandler.postDelayed(firstFrameGuardRunnable, 400L)
    }

    private fun stopActivePlaybackOnMainThread() {
        mainHandler.removeCallbacks(firstFrameGuardRunnable)
        decoderRecoveryAttempts = 0
        firstFrameGuardCount = 0
        activeLiveSpec = null
        inMediaMode = false
        inLiveMode = false
        privacyMasked = false
        videoDecoder.stop()
        audioPlayer.stop()
        mediaController.stop()
        surfaceView.visibility = View.GONE
        playerView.visibility = View.GONE
        mediaStatusOverlay.visibility = View.GONE
        blackCurtain.visibility = View.GONE
        hudOverlay.visibility = View.GONE
        standbyLayer.visibility = View.VISIBLE
        refreshStandbyLabels()
    }

    // === StreamServer.Listener 回调 ===

    override fun onLanguageChanged(lang: String, persist: Boolean) {
        if (persist) {
            TvI18n.setLanguage(this, lang)
        } else {
            TvI18n.previewLanguage(lang)
        }
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            applyLanguage()
        }
    }

    override fun onLanguageRevert() {
        TvI18n.revertPreview()
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            applyLanguage()
        }
    }

    override fun onPinChallenge(
        clientName: String,
        pin: String,
        onRemoteApprove: () -> Unit,
        onRemoteReject: () -> Unit
    ) {
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            pendingPinClientName = clientName
            pendingApproveAction = onRemoteApprove
            pendingRejectAction = onRemoteReject
            pinClientText.text = TvI18n.pinChallengeText(clientName)
            pinCodeText.text = pin
            pinAllowBtn.text = TvI18n.pinAllow()
            pinRejectBtn.text = TvI18n.pinReject()
            pinOverlay.visibility = View.VISIBLE
            pinOverlay.bringToFront()
            pinAllowBtn.requestFocus()
        }
    }

    override fun onPinDismiss() {
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            pendingPinClientName = null
            pendingApproveAction = null
            pendingRejectAction = null
            pinOverlay.visibility = View.GONE
            refreshStandbyLabels()
        }
    }

    override fun onClientConnected(clientName: String) {
        connectedClientName = clientName
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            statusLine.text = TvI18n.connectedStatus(clientName)
        }
    }

    override fun onClientDisconnected() {
        connectedClientName = null
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            refreshStandbyLabels()
        }
    }

    override fun onStreamStart(
        width: Int,
        height: Int,
        fps: Int,
        videoCodec: String,
        audioCodec: String,
        sampleRate: Int,
        channels: Int,
        vps: ByteArray?,
        sps: ByteArray?,
        pps: ByteArray?
    ) {
        val spec = ActiveLiveSpec(
            width, height, fps, videoCodec, audioCodec, sampleRate, channels, vps, sps, pps
        )
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            mediaController.stop()
            decoderRecoveryAttempts = 0
            firstFrameGuardCount = 0
            activeLiveSpec = spec
            inMediaMode = false
            inLiveMode = true
            privacyMasked = false
            playerView.visibility = View.GONE
            mediaStatusOverlay.visibility = View.GONE
            hudOverlay.visibility = View.GONE
            standbyLayer.visibility = View.GONE
            blackCurtain.visibility = View.GONE
            surfaceView.visibility = View.VISIBLE

            if (surfaceReady) {
                startLiveDecodersOnMainThread(spec)
            }
        }
    }

    override fun onPrivacyMask(masked: Boolean) {
        mainHandler.post {
            if (isFinishing || isDestroyed || !inLiveMode) return@post
            privacyMasked = masked
            audioPlayer.setPrivacyMuted(masked)
            blackCurtain.visibility = if (masked) View.VISIBLE else View.GONE
        }
    }

    override fun onStreamStop() {
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            stopActivePlaybackOnMainThread()
        }
    }

    override fun onMediaPush(url: String, subUrl: String?, title: String, mediaSeq: Long, startMs: Long) {
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            activeLiveSpec = null
            videoDecoder.stop()
            audioPlayer.stop()
            inLiveMode = false
            inMediaMode = true
            surfaceView.visibility = View.GONE
            blackCurtain.visibility = View.GONE
            standbyLayer.visibility = View.GONE
            playerView.visibility = View.VISIBLE
            hudTitle.text = title
            mediaController.attachAndPlay(playerView, url, subUrl, mediaSeq, startMs)
            showHudTemporarily()
        }
    }

    override fun onMediaCmd(action: String, value: String?) {
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            mediaController.handleCommand(action, value)
            if (inMediaMode) showHudTemporarily()
        }
    }

    override fun onVideoFrame(
        data: ByteArray,
        length: Int,
        ptsUs: Long,
        isKeyframe: Boolean,
        isConfig: Boolean,
        isHevc: Boolean,
        pooled: Boolean
    ) {
        videoDecoder.feedFrame(data, length, ptsUs, isKeyframe, isConfig, isHevc, pooled)
    }

    override fun onAudioFrame(data: ByteArray, length: Int, ptsUs: Long, isLpcm: Boolean) {
        if (isLpcm) {
            audioPlayer.feedLpcmFrame(data, length, ptsUs)
        } else {
            audioPlayer.feedAacFrame(data, length, ptsUs)
        }
    }

    override fun collectTelemetry(): JSONObject {
        val base = JSONObject().apply {
            put("decode_fps", videoDecoder.currentFps.toDouble())
            put("dropped", videoDecoder.totalDropped())
            put("buffer_ms", 20)
        }
        if (inMediaMode) {
            val mediaObj = mediaController.buildTelemetryPayload()
            val keys = mediaObj.keys()
            while (keys.hasNext()) {
                val k = keys.next()
                base.put(k, mediaObj.get(k))
            }
        }
        return base
    }

    private fun dp(value: Int): Int =
        (value * resources.displayMetrics.density + 0.5f).toInt()
}
