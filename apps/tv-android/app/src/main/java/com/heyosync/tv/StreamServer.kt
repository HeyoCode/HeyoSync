package com.heyosync.tv

import android.content.Context
import android.os.Build
import android.util.Base64
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.ByteBuffer
import java.security.SecureRandom
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * HeyoSync V1 私有低延迟与直推协议接收服务：
 * - 控制信道 TCP 19840：4 字节大端长度 + UTF-8 JSON（单帧上限 64 KB）；未鉴权连接绝不踢掉在播合法会话；
 * - 媒体信道 TCP 19841：20 字节定长 "HYSC" 帧头 + H.264 Annex-B / AAC ADTS（上限 4 MB），强制校验已鉴权源 IP + 零分配缓冲复用。
 */
class StreamServer(
    private val context: Context,
    private val trustStore: TrustStore,
    private val deviceName: String,
    private val appVersionName: String,
    private val appVersionCode: Int,
    private val ffmpegAudioAvailable: Boolean,
    private val videoDecoder: LowLatencyVideoDecoder,
    private val listener: Listener
) {
    interface Listener {
        fun onLanguageChanged(lang: String, persist: Boolean)
        fun onLanguageRevert()
        fun onPinChallenge(clientName: String, pin: String, onRemoteApprove: () -> Unit, onRemoteReject: () -> Unit)
        fun onPinDismiss()
        fun onClientConnected(clientName: String)
        fun onClientDisconnected()
        fun onStreamStart(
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
        )
        fun onPrivacyMask(masked: Boolean)
        fun onStreamStop()
        fun onMediaPush(url: String, subUrl: String?, title: String, mediaSeq: Long, startMs: Long = 0L)
        fun onMediaCmd(action: String, value: String?)
        fun onVideoFrame(
            data: ByteArray,
            length: Int,
            ptsUs: Long,
            isKeyframe: Boolean,
            isConfig: Boolean,
            isHevc: Boolean,
            pooled: Boolean
        )
        fun onAudioFrame(data: ByteArray, length: Int, ptsUs: Long, isLpcm: Boolean)
        fun collectTelemetry(): JSONObject
    }

    private class ControlSession(
        val socket: Socket,
        val output: DataOutputStream,
        val clientAddress: InetAddress,
        val authed: AtomicBoolean = AtomicBoolean(false)
    )

    private val running = AtomicBoolean(false)
    private var ctrlServer: ServerSocket? = null
    private var mediaServer: ServerSocket? = null
    private var ctrlThread: Thread? = null
    private var mediaThread: Thread? = null
    private var ctrlSendExecutor: ExecutorService? = null

    @Volatile private var activeSession: ControlSession? = null
    @Volatile private var pendingPinSocket: Socket? = null
    @Volatile private var activeMediaSocket: Socket? = null

    private val pinCacheLock = Any()
    private var cachedPinKey: String? = null
    private var cachedPinCode: String? = null
    private var cachedPinExpiresAt: Long = 0L

    private val sendLock = Any()

    fun start() {
        if (!running.compareAndSet(false, true)) return
        ctrlSendExecutor = Executors.newSingleThreadExecutor { r ->
            Thread(r, "heyosync-ctrl-sender").apply { isDaemon = true }
        }
        ctrlThread = Thread({ runControlLoop() }, "heyosync-ctrl-19840").apply {
            isDaemon = true
            start()
        }
        mediaThread = Thread({ runMediaLoop() }, "heyosync-media-19841").apply {
            isDaemon = true
            start()
        }
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        // 1. 先停掉新接入监听与媒体流，但暂时保留已鉴权控制 Socket，
        //    给刚由 onStop() 排队的 CLIENT_STOP 最多 150ms 优雅写出并 flush，防止桌面误报红字断连故障
        runCatching { pendingPinSocket?.close() }
        runCatching { activeMediaSocket?.close() }
        runCatching { ctrlServer?.close() }
        runCatching { mediaServer?.close() }
        val sender = ctrlSendExecutor
        ctrlSendExecutor = null
        if (sender != null) {
            runCatching { sender.shutdown() }
            runCatching { sender.awaitTermination(150, TimeUnit.MILLISECONDS) }
            runCatching { sender.shutdownNow() }
        }
        val oldSess = activeSession
        activeSession = null
        oldSess?.authed?.set(false)
        runCatching { oldSess?.socket?.close() }
        pendingPinSocket = null
        activeMediaSocket = null
        ctrlServer = null
        mediaServer = null
    }

    /** 电视端 SurfaceView 创建、屏保恢复或硬解自愈后，串行请求桌面端立即补发一帧全新 IDR + SPS/PPS */
    fun notifyStreamReady() {
        val sess = activeSession ?: return
        if (!sess.authed.get()) return
        runCatching {
            ctrlSendExecutor?.execute {
                if (sess.authed.get()) {
                    runCatching {
                        sendJson(sess.output, JSONObject().apply {
                            put("type", "STREAM_READY")
                        })
                    }
                }
            }
        }
    }

    /** 电视端遥控器按返回键或退后台主动退出播放时，断开媒体通道并回传 CLIENT_STOP 通知桌面立即停投恢复本机声音 */
    fun notifyClientStopped() {
        val oldMedia = activeMediaSocket
        activeMediaSocket = null
        runCatching { oldMedia?.close() }
        val sess = activeSession ?: return
        if (!sess.authed.get()) return
        runCatching {
            ctrlSendExecutor?.execute {
                if (sess.authed.get()) {
                    runCatching {
                        sendJson(sess.output, JSONObject().apply {
                            put("type", "CLIENT_STOP")
                        })
                    }
                }
            }
        }
    }

    /** 兼容转码模式下，串行保序将电视遥控器左右键快进/后退请求回传桌面端重定位 FFmpeg 时间轴 */
    fun requestRemoteSeek(deltaSec: Int) {
        val sess = activeSession ?: return
        if (!sess.authed.get()) return
        runCatching {
            ctrlSendExecutor?.execute {
                if (sess.authed.get()) {
                    runCatching {
                        sendJson(sess.output, JSONObject().apply {
                            put("type", "MEDIA_SEEK_REQ")
                            put("delta_sec", deltaSec)
                        })
                    }
                }
            }
        }
    }

    private fun runControlLoop() {
        try {
            val ss = ServerSocket(CONTROL_PORT).apply { reuseAddress = true }
            ctrlServer = ss
            Log.i(TAG, "控制信道已监听 TCP $CONTROL_PORT")
            while (running.get()) {
                val client = runCatching { ss.accept() }.getOrNull() ?: break
                Thread({ handleControlClient(client) }, "heyosync-ctrl-client").apply {
                    isDaemon = true
                    start()
                }
            }
        } catch (e: Exception) {
            if (running.get()) Log.e(TAG, "控制信道异常: ${e.message}")
        }
    }

    private fun handleControlClient(socket: Socket) {
        var mySession: ControlSession? = null
        var telemetryThread: Thread? = null
        val clientAlive = AtomicBoolean(true)
        try {
            socket.tcpNoDelay = true
            // 握手阶段限定 8s 读超时，杜绝半开连接永久泄漏工作线程
            socket.soTimeout = 8_000
            val input = DataInputStream(BufferedInputStream(socket.getInputStream()))
            val output = DataOutputStream(socket.getOutputStream())

            val firstMsg = readJsonFrame(input) ?: return
            if (firstMsg.optString("type") != "HELLO") return
            val clientId = firstMsg.optString("client_id").ifEmpty { "unknown" }
            val clientName = firstMsg.optString("client_name").ifEmpty { "Windows PC" }
            val pubkeyFp = firstMsg.optString("pubkey_fp")
            val helloLang = firstMsg.optString("lang")

            if (!trustStore.isTrusted(clientId, pubkeyFp)) {
                val prevPin = pendingPinSocket
                pendingPinSocket = socket
                if (prevPin != null && prevPin !== socket) {
                    runCatching { prevPin.close() }
                }
                // 仅当目前没有活跃已鉴权投屏会话时才临时预览 PIN 弹窗语言
                if (helloLang.isNotBlank() && activeSession?.authed?.get() != true) {
                    listener.onLanguageChanged(helloLang, persist = false)
                }

                val cacheKey = "$clientId|$pubkeyFp"
                val pin = synchronized(pinCacheLock) {
                    val now = System.currentTimeMillis()
                    if (cachedPinKey == cacheKey && cachedPinCode != null && now < cachedPinExpiresAt) {
                        cachedPinCode!!
                    } else {
                        val generated = "%04d".format(SecureRandom().nextInt(10_000))
                        cachedPinKey = cacheKey
                        cachedPinCode = generated
                        cachedPinExpiresAt = now + 60_000L
                        generated
                    }
                }
                val approved = AtomicBoolean(false)
                val rejected = AtomicBoolean(false)
                sendJson(output, JSONObject().apply {
                    put("type", "PIN_REQUIRED")
                    put("expires_sec", 60)
                })
                listener.onPinChallenge(
                    clientName,
                    pin,
                    onRemoteApprove = {
                        trustStore.trustClient(clientId, pubkeyFp)
                        synchronized(pinCacheLock) { cachedPinKey = null; cachedPinCode = null }
                        approved.set(true)
                    },
                    onRemoteReject = {
                        synchronized(pinCacheLock) { cachedPinKey = null; cachedPinCode = null }
                        // 仅标记 rejected，由 250ms 轮询循环优雅发出 AUTH_DENIED 后再关闭 Socket
                        rejected.set(true)
                    }
                )

                socket.soTimeout = 250
                val deadline = System.currentTimeMillis() + 60_000L
                while (running.get() && System.currentTimeMillis() < deadline && !approved.get() && !rejected.get()) {
                    try {
                        val msg = readJsonFrame(input)
                        if (msg == null) {
                            rejected.set(true)
                            break
                        }
                        if (msg.optString("type") == "PIN_VERIFY") {
                            if (msg.optString("pin").trim() == pin) {
                                trustStore.trustClient(clientId, pubkeyFp)
                                synchronized(pinCacheLock) { cachedPinKey = null; cachedPinCode = null }
                                approved.set(true)
                                break
                            } else {
                                sendJson(output, JSONObject().apply {
                                    put("type", "PIN_ERROR")
                                    put("message", TvI18n.pinWrongMessage())
                                })
                            }
                        }
                    } catch (_: java.net.SocketTimeoutException) {
                    }
                }
                if (pendingPinSocket === socket) {
                    pendingPinSocket = null
                    listener.onPinDismiss()
                }

                if (!approved.get()) {
                    if (activeSession?.authed?.get() != true) {
                        listener.onLanguageRevert()
                    }
                    runCatching {
                        sendJson(output, JSONObject().apply {
                            put("type", "AUTH_DENIED")
                        })
                    }
                    return
                }
            }

            // 先完成耗时 30~200ms 的硬件能力扫描，再退役旧连接并立即发送 HELLO_ACK，极大压缩换连空窗杜绝误报断连
            val avcLimits = LowLatencyVideoDecoder.queryHardwareAvcLimits(context)
            val hevcLimits = LowLatencyVideoDecoder.queryHardwareHevcLimits(context)
            val hevcMain10 = LowLatencyVideoDecoder.queryHardwareHevcMain10(context)
            val vodAvcLimits = LowLatencyVideoDecoder.queryVodAvcLimits(context)
            val vodHevcLimits = LowLatencyVideoDecoder.queryVodHevcLimits(context)
            val vodHevcMain10 = LowLatencyVideoDecoder.queryVodHevcMain10(context)
            val supportsHdr10 = LowLatencyVideoDecoder.queryDisplayHdr10(context)
            val supportsDolbyVision = LowLatencyVideoDecoder.queryDisplayDolbyVision(context)
            val totalRamMb = LowLatencyVideoDecoder.queryTotalRamMb(context)
            val videoCodecs = if (hevcLimits != null) listOf("h264", "hevc") else listOf("h264")
            val audioCodecs = LowLatencyVideoDecoder.querySupportedAudioCodecs(ffmpegAudioAvailable)

            // 鉴权正式通过：原子替换旧会话（旧连接在此刻才被安全退役，防止未鉴权误连打断在播流）
            val newSess = ControlSession(socket, output, socket.inetAddress, AtomicBoolean(true))
            val prevSess = activeSession
            activeSession = newSess
            mySession = newSess
            if (prevSess != null && prevSess !== newSess) {
                prevSess.authed.set(false)
                runCatching { prevSess.socket.close() }
            }

            if (helloLang.isNotBlank()) {
                listener.onLanguageChanged(helloLang, persist = true)
            }

            socket.soTimeout = 0
            sendJson(output, JSONObject().apply {
                put("type", "HELLO_ACK")
                put("device_name", deviceName)
                put("app_version", appVersionName)
                put("version_code", appVersionCode)
                put("sdk_int", Build.VERSION.SDK_INT)
                put("max_width", avcLimits[0])
                put("max_height", avcLimits[1])
                put("max_blocks_per_sec", avcLimits[2])
                if (hevcLimits != null) {
                    put("hevc_max_width", hevcLimits[0])
                    put("hevc_max_height", hevcLimits[1])
                    put("hevc_max_blocks_per_sec", hevcLimits[2])
                }
                put("hevc_main10", hevcMain10)
                put("vod_max_width", vodAvcLimits[0])
                put("vod_max_height", vodAvcLimits[1])
                if (vodHevcLimits != null) {
                    put("vod_hevc_max_width", vodHevcLimits[0])
                    put("vod_hevc_max_height", vodHevcLimits[1])
                }
                put("vod_hevc_main10", vodHevcMain10)
                put("supports_hdr10", supportsHdr10)
                put("supports_dolby_vision", supportsDolbyVision)
                put("total_ram_mb", totalRamMb)
                put("supports_hls", true)
                put("video_codecs", JSONArray(videoCodecs))
                put("audio_ext", JSONArray(audioCodecs))
            })
            listener.onClientConnected(clientName)

            telemetryThread = Thread({
                while (running.get() && clientAlive.get() && newSess.authed.get()) {
                    try {
                        Thread.sleep(1000)
                        if (!clientAlive.get() || !newSess.authed.get()) break
                        val t = listener.collectTelemetry()
                        t.put("type", "TELEMETRY")
                        sendJson(output, t)
                    } catch (_: InterruptedException) {
                        break
                    } catch (_: Exception) {
                        // 写失败说明电脑端已断网/拔网线（半开连接），主动关闭 Socket 唤醒阻塞的 readJsonFrame！
                        if (clientAlive.get()) {
                            runCatching { socket.close() }
                        }
                        break
                    }
                }
            }, "heyosync-telemetry").apply {
                isDaemon = true
                start()
            }

            while (running.get() && newSess.authed.get()) {
                val msg = readJsonFrame(input) ?: break
                when (msg.optString("type")) {
                    "CLOCK_PING" -> {
                        sendJson(output, JSONObject().apply {
                            put("type", "CLOCK_PONG")
                            put("t0_us", msg.optLong("t0_us", 0L))
                            put("tv_us", System.nanoTime() / 1000L)
                        })
                    }
                    "STREAM_START" -> {
                        val vpsB64 = msg.optString("vps_b64")
                        val spsB64 = msg.optString("sps_b64")
                        val ppsB64 = msg.optString("pps_b64")
                        val vps = vpsB64.takeIf { it.isNotBlank() }?.let {
                            runCatching { Base64.decode(it, Base64.DEFAULT) }.getOrNull()
                        }
                        val sps = spsB64.takeIf { it.isNotBlank() }?.let {
                            runCatching { Base64.decode(it, Base64.DEFAULT) }.getOrNull()
                        }
                        val pps = ppsB64.takeIf { it.isNotBlank() }?.let {
                            runCatching { Base64.decode(it, Base64.DEFAULT) }.getOrNull()
                        }
                        listener.onStreamStart(
                            width = msg.optInt("width", 1920),
                            height = msg.optInt("height", 1080),
                            fps = msg.optInt("fps", 30),
                            videoCodec = msg.optString("video", "h264").lowercase(),
                            audioCodec = msg.optString("audio", "aac").lowercase(),
                            sampleRate = msg.optInt("sample_rate", 48_000),
                            channels = msg.optInt("channels", 2),
                            vps = vps,
                            sps = sps,
                            pps = pps
                        )
                    }
                    "STREAM_PAUSE" -> {
                        listener.onPrivacyMask(msg.optBoolean("black_mask", true))
                    }
                    "STREAM_STOP" -> {
                        val oldMedia = activeMediaSocket
                        activeMediaSocket = null
                        runCatching { oldMedia?.close() }
                        listener.onStreamStop()
                    }
                    "MEDIA_PUSH" -> {
                        val oldMedia = activeMediaSocket
                        activeMediaSocket = null
                        runCatching { oldMedia?.close() }
                        val url = msg.optString("url")
                        val sub = msg.optString("sub_url").takeIf { it.isNotBlank() }
                        val title = msg.optString("title").ifBlank { TvI18n.defaultMediaTitle() }
                        val mediaSeq = msg.optLong("media_seq", 0L)
                        val startMs = msg.optLong("start_ms", 0L).coerceAtLeast(0L)
                        if (url.isNotBlank()) {
                            listener.onMediaPush(url, sub, title, mediaSeq, startMs)
                        }
                    }
                    "MEDIA_CMD" -> {
                        listener.onMediaCmd(
                            msg.optString("action"),
                            msg.optString("value").takeIf { it.isNotBlank() }
                        )
                    }
                    "SET_LANGUAGE" -> {
                        val nextLang = msg.optString("lang")
                        if (nextLang.isNotBlank()) {
                            listener.onLanguageChanged(nextLang, persist = true)
                        }
                    }
                }
            }
        } catch (e: Exception) {
            Log.i(TAG, "控制连接结束: ${e.message}")
        } finally {
            clientAlive.set(false)
            mySession?.authed?.set(false)
            telemetryThread?.interrupt()
            runCatching { socket.close() }
            runCatching { telemetryThread?.join(250) }
            if (pendingPinSocket === socket) {
                pendingPinSocket = null
                listener.onPinDismiss()
            }
            if (mySession != null && activeSession === mySession) {
                activeSession = null
                val oldMedia = activeMediaSocket
                activeMediaSocket = null
                runCatching { oldMedia?.close() }
                listener.onClientDisconnected()
                listener.onStreamStop()
            }
        }
    }

    private fun runMediaLoop() {
        try {
            val ss = ServerSocket(MEDIA_PORT).apply { reuseAddress = true }
            mediaServer = ss
            Log.i(TAG, "媒体信道已监听 TCP $MEDIA_PORT")
            while (running.get()) {
                val client = runCatching { ss.accept() }.getOrNull() ?: break
                val sess = activeSession
                // 严格校验必须存在已鉴权控制会话且源 IP 完全一致，防止局域网陌生连接抢断在播画面
                if (sess == null || !sess.authed.get() || client.inetAddress != sess.clientAddress) {
                    runCatching { client.close() }
                    continue
                }
                val prev = activeMediaSocket
                activeMediaSocket = client
                if (prev != null && prev !== client) {
                    runCatching { prev.close() }
                }
                Thread({ handleMediaClient(client, sess) }, "heyosync-media-client").apply {
                    isDaemon = true
                    priority = Thread.MAX_PRIORITY
                    start()
                }
            }
        } catch (e: Exception) {
            if (running.get()) Log.e(TAG, "媒体信道异常: ${e.message}")
        }
    }

    private fun handleMediaClient(socket: Socket, boundSession: ControlSession) {
        try {
            socket.tcpNoDelay = true
            socket.receiveBufferSize = 2 * 1024 * 1024
            val input = DataInputStream(BufferedInputStream(socket.getInputStream(), 262_144))
            val hdr = ByteArray(20)
            val hdrBuf = ByteBuffer.wrap(hdr)
            var audioScratch = ByteArray(16_384)

            while (running.get() && activeMediaSocket === socket && boundSession.authed.get()) {
                input.readFully(hdr)
                if (hdr[0] != 0x48.toByte() || hdr[1] != 0x59.toByte() ||
                    hdr[2] != 0x53.toByte() || hdr[3] != 0x43.toByte()
                ) {
                    Log.w(TAG, "媒体帧头魔数不匹配，断开流")
                    break
                }
                val streamType = hdr[4].toInt() and 0xFF
                val flags = hdr[5].toInt() and 0xFF
                hdrBuf.position(8)
                val ptsUs = hdrBuf.long
                val payloadLen = hdrBuf.int
                if (payloadLen <= 0 || payloadLen > MAX_FRAME_BYTES) {
                    Log.w(TAG, "媒体帧体积异常: $payloadLen")
                    break
                }

                if (activeMediaSocket !== socket || !boundSession.authed.get()) {
                    break
                }

                when (streamType) {
                    1, 3 -> {
                        val buf = videoDecoder.borrowBuffer(payloadLen)
                        input.readFully(buf, 0, payloadLen)
                        val isKeyframe = (flags and 0x01) != 0
                        val isConfig = (flags and 0x02) != 0
                        listener.onVideoFrame(
                            buf,
                            payloadLen,
                            ptsUs,
                            isKeyframe,
                            isConfig,
                            isHevc = (streamType == 3),
                            pooled = true
                        )
                    }
                    2, 4 -> {
                        if (audioScratch.size < payloadLen) {
                            audioScratch = ByteArray(payloadLen)
                        }
                        input.readFully(audioScratch, 0, payloadLen)
                        listener.onAudioFrame(audioScratch, payloadLen, ptsUs, isLpcm = (streamType == 4))
                    }
                    else -> {
                        var rem = payloadLen
                        while (rem > 0) {
                            val skipped = input.skipBytes(rem)
                            if (skipped <= 0) return
                            rem -= skipped
                        }
                    }
                }
            }
        } catch (_: Exception) {
        } finally {
            runCatching { socket.close() }
            if (activeMediaSocket === socket) {
                activeMediaSocket = null
            }
        }
    }

    private fun readJsonFrame(input: DataInputStream): JSONObject? {
        val len = try {
            input.readInt()
        } catch (_: java.io.EOFException) {
            return null
        }
        if (len <= 0 || len > 65_536) return null
        val buf = ByteArray(len)
        input.readFully(buf)
        return JSONObject(String(buf, Charsets.UTF_8))
    }

    private fun sendJson(output: DataOutputStream, obj: JSONObject) {
        val bytes = obj.toString().toByteArray(Charsets.UTF_8)
        synchronized(sendLock) {
            output.writeInt(bytes.size)
            output.write(bytes)
            output.flush()
        }
    }

    companion object {
        private const val TAG = "HeyoSyncServer"
        const val CONTROL_PORT = 19840
        const val MEDIA_PORT = 19841
        private const val MAX_FRAME_BYTES = 4 * 1024 * 1024
    }
}
