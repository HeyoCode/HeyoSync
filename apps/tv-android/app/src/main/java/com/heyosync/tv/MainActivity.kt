package com.heyosync.tv

import android.app.Activity
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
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
 * - 零后台常驻服务、无悬浮窗抢屏权限，退出即释放全部内存；
 * - 10 英尺遥控器友好深色防刺眼待机页 + 首次陌生电脑 4 位 PIN 确认浮层；
 * - 支持 50~150ms 超低延迟实时投屏（SurfaceView + 黑屏遮罩）与 4K MKV 原画直推（Media3 + 4 秒自动隐退 HUD）。
 */
class MainActivity : Activity(), StreamServer.Listener {

    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var trustStore: TrustStore
    private lateinit var discovery: DiscoveryBroadcaster
    private lateinit var mediaController: DirectMediaController
    private val videoDecoder = LowLatencyVideoDecoder()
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

    @Volatile private var connectedClientName: String? = null
    @Volatile private var pendingPinClientName: String? = null
    @Volatile private var lastMediaState: String? = null
    @Volatile private var lastMediaPct: Int = 0
    @Volatile private var lastMediaErr: String? = null

    private class ActiveLiveSpec(
        val width: Int,
        val height: Int,
        val fps: Int,
        val sampleRate: Int,
        val channels: Int,
        val sps: ByteArray?,
        val pps: ByteArray?
    )

    @Volatile private var surfaceReady = false
    @Volatile private var inMediaMode = false
    @Volatile private var inLiveMode = false
    @Volatile private var activeLiveSpec: ActiveLiveSpec? = null
    private var pendingApproveAction: (() -> Unit)? = null
    private var pendingRejectAction: (() -> Unit)? = null

    private val hideHudRunnable = Runnable {
        hudOverlay.visibility = View.GONE
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        TvI18n.init(this)

        trustStore = TrustStore(this)
        discovery = DiscoveryBroadcaster(this)
        mediaController = DirectMediaController(this) { state, pct, errMsg ->
            mainHandler.post {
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

        discovery.start()
        streamServer = StreamServer(
            trustStore = trustStore,
            deviceName = discovery.deviceDisplayName,
            appVersionName = discovery.appVersionName,
            appVersionCode = discovery.appVersionCode,
            ffmpegAudioAvailable = mediaController.ffmpegAudioAvailable,
            listener = this
        ).also { it.start() }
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
        if (inMediaMode) {
            when (keyCode) {
                KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> {
                    mediaController.handleCommand("toggle", null)
                    showHudTemporarily()
                    return true
                }
                KeyEvent.KEYCODE_DPAD_LEFT -> {
                    if (mediaController.isTranscodeStream) {
                        streamServer?.requestRemoteSeek(-15)
                    } else {
                        mediaController.seekRelativeMs(-15_000L)
                    }
                    showHudTemporarily()
                    return true
                }
                KeyEvent.KEYCODE_DPAD_RIGHT -> {
                    if (mediaController.isTranscodeStream) {
                        streamServer?.requestRemoteSeek(15)
                    } else {
                        mediaController.seekRelativeMs(15_000L)
                    }
                    showHudTemporarily()
                    return true
                }
                KeyEvent.KEYCODE_BACK -> {
                    onStreamStop()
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

        // 1. 实时投屏全屏 SurfaceView（支持首次延迟创建及屏保恢复后自动重建硬解器并通知电脑补发 IDR）
        surfaceView = SurfaceView(this).apply {
            visibility = View.GONE
            holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {
                    surfaceReady = true
                    val spec = activeLiveSpec
                    if (inLiveMode && spec != null) {
                        startLiveDecoders(spec)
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

        // 2. Media3 4K 影片直推全屏 PlayerView
        playerView = PlayerView(this).apply {
            visibility = View.GONE
            useController = false
            setBackgroundColor(Color.BLACK)
        }
        root.addView(playerView, FrameLayout.LayoutParams(-1, -1))

        // 2.5 影片缓冲与解码报错可视化浮层（彻底告别大文件缓冲或解码受阻时的纯黑屏干等）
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
        root.addView(
            mediaStatusOverlay,
            FrameLayout.LayoutParams(dp(640), -2, Gravity.CENTER)
        )

        // 3. 黑屏隐私遮罩幕布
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

        // 4. 影片直推极简底部 HUD（遥控器唤出 4 秒自动隐退）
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

        // 5. 纯前台 10 英尺深色待机页（遥控器方向键友好焦点）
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

        // 6. 首次陌生电脑 4 位 PIN 信任确认弹窗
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
        val ip = DiscoveryBroadcaster.findBestLocalIpv4()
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
            pendingPinClientName = null
            pinOverlay.visibility = View.GONE
            refreshStandbyLabels()
        }
    }

    override fun onClientConnected(clientName: String) {
        connectedClientName = clientName
        mainHandler.post {
            statusLine.text = TvI18n.connectedStatus(clientName)
        }
    }

    private fun startLiveDecoders(spec: ActiveLiveSpec) {
        // 严禁调用 holder.setFixedSize 锁死 1080p UI 缓冲：保持 setSizeFromLayout 让 MediaCodec 直接将 2K/4K 缓冲送入电视 4K VPP 硬件视频层点对点输出！
        runCatching {
            surfaceView.holder.setSizeFromLayout()
        }
        runCatching {
            videoDecoder.start(
                surface = surfaceView.holder.surface,
                width = spec.width,
                height = spec.height,
                fps = spec.fps,
                sps = spec.sps,
                pps = spec.pps
            )
        }.onFailure {
            android.util.Log.e("HeyoSyncTV", "启动视频解码器异常: ${it.message}", it)
        }
        // 独立异常隔离：老电视音频独占失败绝不拖崩视频或闪退
        runCatching {
            audioPlayer.muted = false
            audioPlayer.start(spec.sampleRate, spec.channels)
        }.onFailure {
            android.util.Log.w("HeyoSyncTV", "启动音频播放器受限（画面继续正常输出）: ${it.message}")
        }
        // 通知桌面端 Surface 与解码器已就绪，33ms 内立即补发全新 IDR
        streamServer?.notifyStreamReady()
    }

    override fun onStreamStart(
        width: Int,
        height: Int,
        fps: Int,
        sampleRate: Int,
        channels: Int,
        sps: ByteArray?,
        pps: ByteArray?
    ) {
        val spec = ActiveLiveSpec(width, height, fps, sampleRate, channels, sps, pps)
        activeLiveSpec = spec
        mainHandler.post {
            mediaController.stop()
            inMediaMode = false
            inLiveMode = true
            playerView.visibility = View.GONE
            mediaStatusOverlay.visibility = View.GONE
            hudOverlay.visibility = View.GONE
            standbyLayer.visibility = View.GONE
            blackCurtain.visibility = View.GONE
            surfaceView.visibility = View.VISIBLE

            if (surfaceReady) {
                startLiveDecoders(spec)
            }
        }
    }

    override fun onPrivacyMask(masked: Boolean) {
        audioPlayer.muted = masked
        mainHandler.post {
            blackCurtain.visibility = if (masked) View.VISIBLE else View.GONE
        }
    }

    override fun onStreamStop() {
        activeLiveSpec = null
        connectedClientName = null
        videoDecoder.stop()
        audioPlayer.stop()
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            mediaController.stop()
            inMediaMode = false
            inLiveMode = false
            surfaceView.visibility = View.GONE
            playerView.visibility = View.GONE
            mediaStatusOverlay.visibility = View.GONE
            blackCurtain.visibility = View.GONE
            hudOverlay.visibility = View.GONE
            standbyLayer.visibility = View.VISIBLE
            refreshStandbyLabels()
        }
    }

    override fun onMediaPush(url: String, subUrl: String?, title: String) {
        activeLiveSpec = null
        videoDecoder.stop()
        audioPlayer.stop()
        mainHandler.post {
            inLiveMode = false
            inMediaMode = true
            surfaceView.visibility = View.GONE
            blackCurtain.visibility = View.GONE
            standbyLayer.visibility = View.GONE
            playerView.visibility = View.VISIBLE
            hudTitle.text = title
            mediaController.attachAndPlay(playerView, url, subUrl)
            showHudTemporarily()
        }
    }

    override fun onMediaCmd(action: String, value: String?) {
        mainHandler.post {
            mediaController.handleCommand(action, value)
            if (inMediaMode) showHudTemporarily()
        }
    }

    override fun onVideoFrame(data: ByteArray, ptsUs: Long, isKeyframe: Boolean, isConfig: Boolean) {
        videoDecoder.feedFrame(data, ptsUs, isKeyframe, isConfig)
    }

    override fun onAudioFrame(data: ByteArray, ptsUs: Long) {
        audioPlayer.feedAacFrame(data, ptsUs)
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
