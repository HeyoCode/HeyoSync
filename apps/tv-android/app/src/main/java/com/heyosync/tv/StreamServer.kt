package com.heyosync.tv

import android.os.Build
import android.util.Base64
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.ServerSocket
import java.net.Socket
import java.nio.ByteBuffer
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicBoolean

/**
 * HeyoSync V1 私有低延迟与直推协议接收服务：
 * - 控制信道 TCP 19840：4 字节大端长度 + UTF-8 JSON（单帧上限 64 KB）
 * - 媒体信道 TCP 19841：20 字节定长 "HYSC" 帧头 + H.264 Annex-B / AAC ADTS（上限 4 MB），独立客户端线程防半开连接假死
 */
class StreamServer(
    private val trustStore: TrustStore,
    private val deviceName: String,
    private val appVersionName: String,
    private val appVersionCode: Int,
    private val ffmpegAudioAvailable: Boolean,
    private val listener: Listener
) {
    interface Listener {
        fun onLanguageChanged(lang: String, persist: Boolean)
        fun onLanguageRevert()
        fun onPinChallenge(clientName: String, pin: String, onRemoteApprove: () -> Unit, onRemoteReject: () -> Unit)
        fun onPinDismiss()
        fun onClientConnected(clientName: String)
        fun onStreamStart(
            width: Int,
            height: Int,
            fps: Int,
            sampleRate: Int,
            channels: Int,
            sps: ByteArray?,
            pps: ByteArray?
        )
        fun onPrivacyMask(masked: Boolean)
        fun onStreamStop()
        fun onMediaPush(url: String, subUrl: String?, title: String)
        fun onMediaCmd(action: String, value: String?)
        fun onVideoFrame(data: ByteArray, ptsUs: Long, isKeyframe: Boolean, isConfig: Boolean)
        fun onAudioFrame(data: ByteArray, ptsUs: Long)
        fun collectTelemetry(): JSONObject
    }

    private val running = AtomicBoolean(false)
    private var ctrlServer: ServerSocket? = null
    private var mediaServer: ServerSocket? = null
    private var ctrlThread: Thread? = null
    private var mediaThread: Thread? = null
    @Volatile private var activeCtrlSocket: Socket? = null
    @Volatile private var activeMediaSocket: Socket? = null

    private val pinCacheLock = Any()
    private var cachedPinKey: String? = null
    private var cachedPinCode: String? = null
    private var cachedPinExpiresAt: Long = 0L

    @Volatile private var activeAuthed = false
    @Volatile private var activeClientOut: DataOutputStream? = null
    private val sendLock = Any()

    fun start() {
        if (!running.compareAndSet(false, true)) return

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
        activeAuthed = false
        runCatching { activeCtrlSocket?.close() }
        runCatching { activeMediaSocket?.close() }
        runCatching { ctrlServer?.close() }
        runCatching { mediaServer?.close() }
        activeCtrlSocket = null
        activeMediaSocket = null
        ctrlServer = null
        mediaServer = null
    }

    /** 电视端 SurfaceView 创建或从后台屏保恢复后，主动请求桌面端立即补发一帧全新 IDR + SPS/PPS */
    fun notifyStreamReady() {
        val out = activeClientOut ?: return
        Thread({
            runCatching {
                sendJson(out, JSONObject().apply {
                    put("type", "STREAM_READY")
                })
            }
        }, "heyosync-send-ready").apply {
            isDaemon = true
            start()
        }
    }

    /** 兼容转码模式下，将电视遥控器左右键快进/后退请求回传桌面端重定位 FFmpeg 时间轴 */
    fun requestRemoteSeek(deltaSec: Int) {
        val out = activeClientOut ?: return
        Thread({
            runCatching {
                sendJson(out, JSONObject().apply {
                    put("type", "MEDIA_SEEK_REQ")
                    put("delta_sec", deltaSec)
                })
            }
        }, "heyosync-send-seek").apply {
            isDaemon = true
            start()
        }
    }

    private fun runControlLoop() {
        try {
            val ss = ServerSocket(CONTROL_PORT).apply { reuseAddress = true }
            ctrlServer = ss
            Log.i(TAG, "控制信道已监听 TCP $CONTROL_PORT")
            while (running.get()) {
                val client = runCatching { ss.accept() }.getOrNull() ?: break
                val prev = activeCtrlSocket
                activeCtrlSocket = client
                runCatching { prev?.close() }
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
        socket.tcpNoDelay = true
        socket.soTimeout = 0
        var telemetryThread: Thread? = null
        try {
            val input = DataInputStream(BufferedInputStream(socket.getInputStream()))
            val output = DataOutputStream(socket.getOutputStream())
            activeClientOut = output

            val firstMsg = readJsonFrame(input) ?: return
            if (firstMsg.optString("type") != "HELLO") return
            val clientId = firstMsg.optString("client_id").ifEmpty { "unknown" }
            val clientName = firstMsg.optString("client_name").ifEmpty { "Windows PC" }
            val pubkeyFp = firstMsg.optString("pubkey_fp")
            val helloLang = firstMsg.optString("lang")
            // 未通过 PIN 鉴权前仅作会话临时预览（persist = false），杜绝局域网未授权设备持久化篡改语言
            if (helloLang.isNotBlank()) {
                listener.onLanguageChanged(helloLang, persist = false)
            }

            if (!trustStore.isTrusted(clientId, pubkeyFp)) {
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
                        rejected.set(true)
                        Thread({ runCatching { socket.close() } }, "heyosync-pin-reject").apply {
                            isDaemon = true
                            start()
                        }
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
                socket.soTimeout = 0
                if (activeCtrlSocket === socket) {
                    listener.onPinDismiss()
                }

                if (!approved.get()) {
                    listener.onLanguageRevert()
                    runCatching {
                        sendJson(output, JSONObject().apply {
                            put("type", "AUTH_DENIED")
                        })
                    }
                    return
                }
            }

            // 鉴权通过后正式持久化电脑端语言
            if (helloLang.isNotBlank()) {
                listener.onLanguageChanged(helloLang, persist = true)
            }

            activeAuthed = true
            val avcLimits = LowLatencyVideoDecoder.queryHardwareAvcLimits()
            sendJson(output, JSONObject().apply {
                put("type", "HELLO_ACK")
                put("device_name", deviceName)
                put("app_version", appVersionName)
                put("version_code", appVersionCode)
                put("sdk_int", Build.VERSION.SDK_INT)
                put("max_width", avcLimits[0])
                put("max_height", avcLimits[1])
                put("max_blocks_per_sec", avcLimits[2])
                put("video_codecs", JSONArray(listOf("h264")))
                put(
                    "audio_ext",
                    JSONArray(
                        if (ffmpegAudioAvailable) listOf("ac3", "eac3", "dts", "flac", "aac")
                        else listOf("aac", "mp3", "pcm")
                    )
                )
            })
            listener.onClientConnected(clientName)

            val clientAlive = AtomicBoolean(true)
            telemetryThread = Thread({
                while (running.get() && clientAlive.get()) {
                    try {
                        Thread.sleep(1000)
                        val t = listener.collectTelemetry()
                        t.put("type", "TELEMETRY")
                        sendJson(output, t)
                    } catch (_: Exception) {
                        break
                    }
                }
            }, "heyosync-telemetry").apply {
                isDaemon = true
                start()
            }

            while (running.get()) {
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
                        val spsB64 = msg.optString("sps_b64")
                        val ppsB64 = msg.optString("pps_b64")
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
                            sampleRate = msg.optInt("sample_rate", 48_000),
                            channels = msg.optInt("channels", 2),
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
                        if (url.isNotBlank()) {
                            listener.onMediaPush(url, sub, title)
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
            clientAlive.set(false)
        } catch (e: Exception) {
            Log.i(TAG, "控制连接断开: ${e.message}")
        } finally {
            if (activeCtrlSocket === socket) {
                activeAuthed = false
                activeClientOut = null
                activeCtrlSocket = null
                val oldMedia = activeMediaSocket
                activeMediaSocket = null
                runCatching { oldMedia?.close() }
                listener.onPinDismiss()
                listener.onStreamStop()
            }
            telemetryThread?.interrupt()
            runCatching { socket.close() }
        }
    }

    private fun runMediaLoop() {
        try {
            val ss = ServerSocket(MEDIA_PORT).apply { reuseAddress = true }
            mediaServer = ss
            Log.i(TAG, "媒体信道已监听 TCP $MEDIA_PORT")
            while (running.get()) {
                val client = runCatching { ss.accept() }.getOrNull() ?: break
                // 新媒体连接接入时立即关闭可能残留的半开旧连接，并在独立线程处理，绝不阻塞 accept()
                val prev = activeMediaSocket
                activeMediaSocket = client
                runCatching { prev?.close() }
                Thread({ handleMediaClient(client) }, "heyosync-media-client").apply {
                    isDaemon = true
                    start()
                }
            }
        } catch (e: Exception) {
            if (running.get()) Log.e(TAG, "媒体信道异常: ${e.message}")
        }
    }

    private fun handleMediaClient(socket: Socket) {
        socket.tcpNoDelay = true
        socket.soTimeout = 15_000
        socket.receiveBufferSize = 512 * 1024
        try {
            val input = DataInputStream(BufferedInputStream(socket.getInputStream(), 64 * 1024))
            val hdr = ByteArray(FRAME_HEADER_LEN)
            while (running.get()) {
                input.readFully(hdr)
                if (hdr[0] != 'H'.code.toByte() ||
                    hdr[1] != 'Y'.code.toByte() ||
                    hdr[2] != 'S'.code.toByte() ||
                    hdr[3] != 'C'.code.toByte()
                ) {
                    Log.w(TAG, "收到非法媒体帧魔数，关闭连接")
                    break
                }
                val streamType = hdr[4].toInt() and 0xFF
                val flags = hdr[5].toInt() and 0xFF
                val bb = ByteBuffer.wrap(hdr, 8, 12)
                val ptsUs = bb.long
                val payloadLen = bb.int
                if (payloadLen <= 0 || payloadLen > MAX_MEDIA_PAYLOAD) {
                    Log.w(TAG, "媒体帧长度越界: $payloadLen")
                    break
                }
                val payload = ByteArray(payloadLen)
                input.readFully(payload)

                if (!activeAuthed) continue
                when (streamType) {
                    1 -> listener.onVideoFrame(
                        payload,
                        ptsUs,
                        isKeyframe = (flags and 0x01) != 0,
                        isConfig = (flags and 0x02) != 0
                    )
                    2 -> listener.onAudioFrame(payload, ptsUs)
                }
            }
        } catch (e: Exception) {
            Log.i(TAG, "媒体连接结束: ${e.message}")
        } finally {
            if (activeMediaSocket === socket) {
                activeMediaSocket = null
            }
            runCatching { socket.close() }
        }
    }

    private fun readJsonFrame(input: DataInputStream): JSONObject? {
        return try {
            val len = input.readInt()
            if (len <= 0 || len > MAX_CTRL_PAYLOAD) return null
            val bytes = ByteArray(len)
            input.readFully(bytes)
            JSONObject(String(bytes, Charsets.UTF_8))
        } catch (e: java.net.SocketTimeoutException) {
            throw e
        } catch (_: Exception) {
            null
        }
    }

    private fun sendJson(output: DataOutputStream, json: JSONObject) {
        val bytes = json.toString().toByteArray(Charsets.UTF_8)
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
        private const val FRAME_HEADER_LEN = 20
        private const val MAX_CTRL_PAYLOAD = 64 * 1024
        private const val MAX_MEDIA_PAYLOAD = 4 * 1024 * 1024
    }
}
