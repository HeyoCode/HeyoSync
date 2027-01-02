package com.heyosync.tv

import android.app.ActivityManager
import android.content.Context
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import java.nio.ByteBuffer
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * 超低延迟硬件双栈视频解码直出管线（H.265/HEVC + H.264/AVC，向下兼容 Android 5.0+ 老款电视 OMX 与现代 C2 MediaCodec）：
 * 1) 结合设备 SDK 与物理内存安全探测硬件 HEVC / AVC 上限（<=1.6GB 或 API<=23 老盒子自动钳制 1080p 防爆 ION 内存）；
 * 2) 按帧头显式透传的 `isHevc` + `configLock` 解析参数集，彻底杜绝 19840/19841 并发竞态与跨编码格式 `csd-0` 污染；
 * 3) 原地零复制前缀扫描提取 H.264 SPS/PPS 或 HEVC VPS+SPS+PPS + 轻量 ByteArray 对象池稳态零分配；
 * 4) 实时暴露 `latestRenderedPtsUs` 与 `hasRenderedFirstFrame`，供音频锁相与首帧守护协同。
 */
class LowLatencyVideoDecoder(
    private val onDecoderError: (() -> Unit)? = null
) {

    private class QueuedFrame(
        val data: ByteArray,
        val size: Int,
        val ptsUs: Long,
        val isKeyframe: Boolean,
        val isConfig: Boolean,
        val pooled: Boolean
    )

    private var codec: MediaCodec? = null
    private var inputThread: Thread? = null
    private var outputThread: Thread? = null
    private val running = AtomicBoolean(false)
    private val errorNotified = AtomicBoolean(false)
    private val renderedFrames = AtomicInteger(0)
    private val droppedFrames = AtomicInteger(0)
    private val frameQueue = ArrayBlockingQueue<QueuedFrame>(28)
    private val bufferPool = ArrayBlockingQueue<ByteArray>(32)
    private val queueLock = Any()
    private val configLock = Any()

    @Volatile private var activeMime: String = MediaFormat.MIMETYPE_VIDEO_AVC
    @Volatile private var configured = false
    @Volatile private var needKeyframeSync = true
    private var pendingConfigResend = false
    @Volatile private var cachedVps: ByteArray? = null
    @Volatile private var cachedSps: ByteArray? = null
    @Volatile private var cachedPps: ByteArray? = null
    @Volatile private var cachedConfigAnnexB: ByteArray? = null

    private var fpsWindowStartMs = System.currentTimeMillis()
    @Volatile var currentFps: Float = 0f
        private set

    @Volatile var hasRenderedFirstFrame: Boolean = false
        private set

    /** 最近一帧已送显画面的微秒时间戳（供音频管线实时对账消除长时唇音漂移） */
    @Volatile var latestRenderedPtsUs: Long = -1L
        private set

    fun totalDropped(): Int = droppedFrames.get()

    /** 从缓冲池租借足够容纳 minSize 的字节数组（不足时按梯度分配，归还后自动稳态复用） */
    fun borrowBuffer(minSize: Int): ByteArray {
        val candidate = bufferPool.poll()
        if (candidate != null && candidate.size >= minSize) {
            return candidate
        }
        val allocSize = when {
            minSize <= 64 * 1024 -> 64 * 1024
            minSize <= 256 * 1024 -> 256 * 1024
            else -> minSize
        }
        return ByteArray(allocSize)
    }

    fun recycleBuffer(buf: ByteArray) {
        if (buf.size <= 3 * 1024 * 1024) {
            bufferPool.offer(buf)
        }
    }

    private fun drainAndRecycleQueue() {
        while (true) {
            val item = frameQueue.poll() ?: break
            if (item.pooled) recycleBuffer(item.data)
        }
    }

    private fun clearCachedConfigLocked() {
        cachedVps = null
        cachedSps = null
        cachedPps = null
        cachedConfigAnnexB = null
    }

    @Synchronized
    fun start(
        surface: Surface,
        width: Int,
        height: Int,
        fps: Int,
        codecMime: String = MediaFormat.MIMETYPE_VIDEO_AVC,
        vps: ByteArray? = null,
        sps: ByteArray? = null,
        pps: ByteArray? = null,
        preferSoftware: Boolean = false
    ) {
        stopKeepConfig()

        val isHevc = codecMime.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true)
        val nextMime = if (isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC

        val w = width.coerceAtLeast(320)
        val h = height.coerceAtLeast(180)
        val safeFps = fps.coerceIn(15, 60)

        val snapSps: ByteArray?
        val snapPps: ByteArray?
        val snapConfig: ByteArray?
        synchronized(configLock) {
            // 编码格式切换（HEVC <-> H.264）时立即清空全部异构缓存，彻底防跨格式 csd 污染
            if (activeMime != nextMime) {
                clearCachedConfigLocked()
            }
            activeMime = nextMime
            if (!isHevc) {
                cachedVps = null
            } else if (vps != null && vps.isNotEmpty()) {
                cachedVps = withAnnexBStartCode(vps)
            }
            if (sps != null && sps.isNotEmpty()) cachedSps = withAnnexBStartCode(sps)
            if (pps != null && pps.isNotEmpty()) cachedPps = withAnnexBStartCode(pps)
            rebuildCachedConfigAnnexBLocked()
            snapSps = cachedSps
            snapPps = cachedPps
            snapConfig = cachedConfigAnnexB
        }

        val mc = openBestDecoder(
            surface = surface,
            mime = nextMime,
            w = w,
            h = h,
            fps = safeFps,
            spsWithSc = snapSps,
            ppsWithSc = snapPps,
            combinedConfig = snapConfig,
            preferSoftware = preferSoftware
        ) ?: return

        synchronized(queueLock) {
            drainAndRecycleQueue()
            needKeyframeSync = true
            pendingConfigResend = false
            snapConfig?.let { cfg ->
                frameQueue.offer(
                    QueuedFrame(cfg, cfg.size, 0L, isKeyframe = false, isConfig = true, pooled = false)
                )
            }
        }

        codec = mc
        hasRenderedFirstFrame = false
        latestRenderedPtsUs = -1L
        errorNotified.set(false)
        configured = true
        running.set(true)
        renderedFrames.set(0)
        droppedFrames.set(0)
        fpsWindowStartMs = System.currentTimeMillis()

        inputThread = Thread({ feedInputsLoop(mc) }, "heyosync-video-in").apply {
            isDaemon = true
            start()
        }
        outputThread = Thread({ drainOutputsLoop(mc) }, "heyosync-video-out").apply {
            isDaemon = true
            start()
        }
    }

    private fun openBestDecoder(
        surface: Surface,
        mime: String,
        w: Int,
        h: Int,
        fps: Int,
        spsWithSc: ByteArray?,
        ppsWithSc: ByteArray?,
        combinedConfig: ByteArray?,
        preferSoftware: Boolean
    ): MediaCodec? {
        val isHevc = mime == MediaFormat.MIMETYPE_VIDEO_HEVC

        fun attachCsd(fmt: MediaFormat) {
            if (isHevc) {
                if (combinedConfig != null && combinedConfig.isNotEmpty()) {
                    fmt.setByteBuffer("csd-0", ByteBuffer.wrap(combinedConfig))
                }
            } else if (spsWithSc != null && ppsWithSc != null) {
                fmt.setByteBuffer("csd-0", ByteBuffer.wrap(spsWithSc))
                fmt.setByteBuffer("csd-1", ByteBuffer.wrap(ppsWithSc))
            }
        }

        // 按分辨率分级输入缓冲：1080p 及以下 1.5MB 保护 1GB 老电视 ION 内存，2K/4K 给足 4MB
        val maxInputBytes = if (w * h <= 1920 * 1088) 1536 * 1024 else 4 * 1024 * 1024

        if (!preferSoftware) {
            // 第 1 档：低延迟硬件解码（KEY_OPERATING_RATE 传合理帧率防海思/老 MTK 芯片拒配）
            runCatching {
                val fmt = MediaFormat.createVideoFormat(mime, w, h).apply {
                    setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInputBytes)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                        setInteger(MediaFormat.KEY_OPERATING_RATE, fps.coerceAtLeast(60))
                    }
                    attachCsd(this)
                }
                val mc = MediaCodec.createDecoderByType(mime)
                try {
                    mc.configure(fmt, surface, null, 0)
                    mc.start()
                    Log.i(TAG, "低延迟硬件解码器启动成功 ($mime ${w}x${h}@${fps}, csd=${combinedConfig != null})")
                    return mc
                } catch (e: Exception) {
                    runCatching { mc.release() }
                    throw e
                }
            }.onFailure {
                Log.w(TAG, "低延迟硬解参数受限 ($mime)，尝试兼容硬解参数: ${it.message}")
            }

            // 第 2 档：兼容硬件解码，仍保留 KEY_MAX_INPUT_SIZE 防大体积 2K/4K IDR 超出默认缓冲被丢弃黑屏
            runCatching {
                val fmt = MediaFormat.createVideoFormat(mime, w, h).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInputBytes)
                    attachCsd(this)
                }
                val mc = MediaCodec.createDecoderByType(mime)
                try {
                    mc.configure(fmt, surface, null, 0)
                    mc.start()
                    Log.i(TAG, "兼容模式硬件解码器启动成功 ($mime ${w}x${h}, maxIn=$maxInputBytes)")
                    return mc
                } catch (e: Exception) {
                    runCatching { mc.release() }
                    throw e
                }
            }.onFailure {
                Log.w(TAG, "带缓冲兼容硬解受限 ($mime)，尝试极简参数硬解: ${it.message}")
            }

            // 第 3 档：极简硬件解码兜底
            runCatching {
                val fmt = MediaFormat.createVideoFormat(mime, w, h).apply {
                    attachCsd(this)
                }
                val mc = MediaCodec.createDecoderByType(mime)
                try {
                    mc.configure(fmt, surface, null, 0)
                    mc.start()
                    Log.i(TAG, "极简模式硬件解码器启动成功 ($mime ${w}x${h})")
                    return mc
                } catch (e: Exception) {
                    runCatching { mc.release() }
                    throw e
                }
            }.onFailure {
                Log.w(TAG, "硬件解码器初始化异常 ($mime)，尝试系统内置软解兜底: ${it.message}")
            }
        }

        val swCandidates = if (isHevc) {
            listOf("c2.android.hevc.decoder", "OMX.google.hevc.decoder")
        } else {
            listOf("c2.android.avc.decoder", "OMX.google.h264.decoder")
        }

        for (swName in swCandidates) {
            val opened = runCatching {
                val fmt = MediaFormat.createVideoFormat(mime, w, h).apply {
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInputBytes)
                    attachCsd(this)
                }
                val mc = MediaCodec.createByCodecName(swName)
                try {
                    mc.configure(fmt, surface, null, 0)
                    mc.start()
                    Log.i(TAG, "已启用系统软件解码器兜底: $swName")
                    mc
                } catch (e: Exception) {
                    runCatching { mc.release() }
                    throw e
                }
            }.getOrNull()
            if (opened != null) return opened
        }
        Log.e(TAG, "所有 $mime 软硬件解码器均初始化失败")
        return null
    }

    /** TCP 19841 读取线程零阻塞调用：携带帧头显式 `isHevc` 标识，彻底杜绝跨信道并发错配 */
    fun feedFrame(
        annexB: ByteArray,
        length: Int,
        ptsUs: Long,
        isKeyframe: Boolean,
        isConfig: Boolean,
        isHevc: Boolean,
        pooled: Boolean = false
    ) {
        if (length <= 0) {
            if (pooled) recycleBuffer(annexB)
            return
        }

        val frameMime = if (isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        var snapConfigForDropRecovery: ByteArray? = null
        if (isConfig || isKeyframe) {
            synchronized(configLock) {
                if (activeMime != frameMime) {
                    if (!running.get()) {
                        // 首包早于主线程 STREAM_START 抵达：先切换至帧自身编码格式并清空旧缓存再解析
                        clearCachedConfigLocked()
                        activeMime = frameMime
                    } else {
                        // 正在运行旧格式解码器时收到异构帧，安全丢弃防污染
                        if (pooled) recycleBuffer(annexB)
                        return
                    }
                }
                extractAndCacheConfigInPlaceLocked(annexB, length, isConfig, isHevc)
                snapConfigForDropRecovery = cachedConfigAnnexB
            }
        } else if (running.get() && activeMime != frameMime) {
            if (pooled) recycleBuffer(annexB)
            return
        }

        if (!running.get() || !configured) {
            if (pooled) recycleBuffer(annexB)
            return
        }

        synchronized(queueLock) {
            if (isConfig) {
                if (pooled) recycleBuffer(annexB)
                // 仅当 VPS+SPS+PPS(HEVC) 或 SPS+PPS(H.264) 完整拼合齐备时才投递进解码器；
                // 若因瞬时队列满入队失败，置 pendingConfigResend 保证下一关键帧前强制前置补发！
                snapConfigForDropRecovery?.let { cfg ->
                    if (frameQueue.offer(QueuedFrame(cfg, cfg.size, ptsUs, false, true, false))) {
                        pendingConfigResend = false
                    } else {
                        pendingConfigResend = true
                    }
                }
                return
            }

            if (needKeyframeSync) {
                if (isKeyframe) {
                    needKeyframeSync = false
                } else {
                    droppedFrames.incrementAndGet()
                    if (pooled) recycleBuffer(annexB)
                    return
                }
            }

            if (frameQueue.remainingCapacity() <= 1) {
                if (isKeyframe) {
                    val cleared = frameQueue.size
                    drainAndRecycleQueue()
                    droppedFrames.addAndGet(cleared)
                    snapConfigForDropRecovery?.let { cfg ->
                        if (frameQueue.offer(QueuedFrame(cfg, cfg.size, ptsUs, false, true, false))) {
                            pendingConfigResend = false
                        }
                    }
                    if (!frameQueue.offer(QueuedFrame(annexB, length, ptsUs, true, false, pooled))) {
                        if (pooled) recycleBuffer(annexB)
                    }
                } else {
                    needKeyframeSync = true
                    droppedFrames.incrementAndGet()
                    if (pooled) recycleBuffer(annexB)
                }
                return
            }

            if (isKeyframe && pendingConfigResend) {
                snapConfigForDropRecovery?.let { cfg ->
                    if (frameQueue.offer(QueuedFrame(cfg, cfg.size, ptsUs, false, true, false))) {
                        pendingConfigResend = false
                    }
                }
            }

            if (!frameQueue.offer(QueuedFrame(annexB, length, ptsUs, isKeyframe, false, pooled))) {
                if (pooled) recycleBuffer(annexB)
            }
        }
    }

    private fun notifyRuntimeError(tag: String, err: Throwable) {
        if (running.get() && errorNotified.compareAndSet(false, true)) {
            Log.e(TAG, "$tag 硬件解码运行异常，触发自愈重建: ${err.message}")
            onDecoderError?.invoke()
        }
    }

    private fun feedInputsLoop(mc: MediaCodec) {
        while (running.get()) {
            val item = try {
                frameQueue.poll(15, TimeUnit.MILLISECONDS)
            } catch (_: InterruptedException) {
                break
            } ?: continue

            try {
                val maxAttempts = if (item.isConfig || item.isKeyframe) 24 else 1
                var inIdx = -1
                var attempt = 0
                while (running.get() && attempt < maxAttempts) {
                    inIdx = mc.dequeueInputBuffer(10_000)
                    if (inIdx >= 0) break
                    attempt++
                }

                if (inIdx >= 0) {
                    val buf = mc.getInputBuffer(inIdx)
                    if (buf != null) {
                        buf.clear()
                        if (item.size <= buf.capacity()) {
                            buf.put(item.data, 0, item.size)
                            val flags = when {
                                item.isConfig -> MediaCodec.BUFFER_FLAG_CODEC_CONFIG
                                item.isKeyframe -> MediaCodec.BUFFER_FLAG_KEY_FRAME
                                else -> 0
                            }
                            mc.queueInputBuffer(inIdx, 0, item.size, item.ptsUs, flags)
                        } else {
                            Log.e(TAG, "输入帧体积(${item.size})超出解码器缓冲上限(${buf.capacity()})")
                            mc.queueInputBuffer(inIdx, 0, 0, 0, 0)
                            synchronized(queueLock) { needKeyframeSync = true }
                            droppedFrames.incrementAndGet()
                        }
                    }
                } else {
                    synchronized(queueLock) { needKeyframeSync = true }
                    droppedFrames.incrementAndGet()
                }
            } catch (e: IllegalStateException) {
                notifyRuntimeError("feedInputsLoop", e)
                break
            } catch (e: Exception) {
                if (running.get()) Log.w(TAG, "feedInputsLoop 异常: ${e.message}")
            } finally {
                if (item.pooled) recycleBuffer(item.data)
            }
        }
    }

    private fun drainOutputsLoop(mc: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        while (running.get()) {
            try {
                val outIdx = mc.dequeueOutputBuffer(info, 15_000)
                if (outIdx >= 0) {
                    val isCfg = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                    val shouldRender = !isCfg && info.size > 0 &&
                        (!hasRenderedFirstFrame || frameQueue.size <= 12)
                    mc.releaseOutputBuffer(outIdx, shouldRender)
                    if (shouldRender) {
                        hasRenderedFirstFrame = true
                        if (info.presentationTimeUs >= 0L) {
                            latestRenderedPtsUs = info.presentationTimeUs
                        }
                        val cnt = renderedFrames.incrementAndGet()
                        val now = System.currentTimeMillis()
                        val elapsed = now - fpsWindowStartMs
                        if (elapsed >= 1000L) {
                            currentFps = (cnt * 1000f) / elapsed.toFloat()
                            renderedFrames.set(0)
                            fpsWindowStartMs = now
                        }
                    } else if (!isCfg && info.size > 0) {
                        droppedFrames.incrementAndGet()
                    }
                }
            } catch (e: IllegalStateException) {
                notifyRuntimeError("drainOutputsLoop", e)
                break
            } catch (e: Exception) {
                if (running.get()) Log.w(TAG, "drainOutputsLoop 异常: ${e.message}")
                break
            }
        }
    }

    /**
     * 原地零分配前缀扫描提取 H.264 SPS(7)/PPS(8) 或 HEVC VPS(32)/SPS(33)/PPS(34)：
     * 必须在持有 configLock 且按帧自身 `isHevc` 类型调用，遇 VCL 图像 Slice 立即早停。
     */
    private fun extractAndCacheConfigInPlaceLocked(
        annexB: ByteArray,
        length: Int,
        pureConfig: Boolean,
        isHevc: Boolean
    ) {
        var updated = false
        var i = 0
        var curNalBodyStart = -1
        var curNalType = -1

        fun commitNal(endExclusive: Int) {
            if (curNalBodyStart in 0 until endExclusive) {
                val nalLen = endExclusive - curNalBodyStart
                if (isHevc) {
                    when (curNalType) {
                        32 -> {
                            cachedVps = copyWith4ByteStartCode(annexB, curNalBodyStart, nalLen)
                            updated = true
                        }
                        33 -> {
                            cachedSps = copyWith4ByteStartCode(annexB, curNalBodyStart, nalLen)
                            updated = true
                        }
                        34 -> {
                            cachedPps = copyWith4ByteStartCode(annexB, curNalBodyStart, nalLen)
                            updated = true
                        }
                    }
                } else {
                    if (curNalType == 7) {
                        cachedSps = copyWith4ByteStartCode(annexB, curNalBodyStart, nalLen)
                        updated = true
                    } else if (curNalType == 8) {
                        cachedPps = copyWith4ByteStartCode(annexB, curNalBodyStart, nalLen)
                        updated = true
                    }
                }
            }
        }

        val scanLimit = if (pureConfig) length else length.coerceAtMost(3072)
        while (i + 3 <= scanLimit) {
            var scLen = 0
            if (annexB[i] == 0.toByte() && annexB[i + 1] == 0.toByte()) {
                if (annexB[i + 2] == 1.toByte()) {
                    scLen = 3
                } else if (i + 4 <= scanLimit && annexB[i + 2] == 0.toByte() && annexB[i + 3] == 1.toByte()) {
                    scLen = 4
                }
            }
            if (scLen > 0) {
                commitNal(i)
                val bodyPos = i + scLen
                if (bodyPos >= length) break
                val firstByte = annexB[bodyPos].toInt() and 0xFF
                val nalType = if (isHevc) (firstByte shr 1) and 0x3F else firstByte and 0x1F

                val isVclSlice = if (isHevc) nalType in 0..21 else (nalType == 5 || nalType == 1)
                if (isVclSlice) {
                    curNalBodyStart = -1
                    break
                }
                curNalBodyStart = bodyPos
                curNalType = nalType
                i = bodyPos + 1
            } else {
                i++
            }
        }
        if (curNalBodyStart >= 0) {
            commitNal(scanLimit)
        }

        if (updated) {
            rebuildCachedConfigAnnexBLocked()
        } else if (pureConfig && length > 0) {
            // 对未含 Annex-B 起始码的纯配置包统一补齐标准 4 字节起始码，保证与 start() 行为一致
            cachedConfigAnnexB = withAnnexBStartCode(annexB.copyOf(length))
        }
    }

    private fun rebuildCachedConfigAnnexBLocked() {
        val isHevc = activeMime == MediaFormat.MIMETYPE_VIDEO_HEVC
        val v = if (isHevc) cachedVps else null
        val s = cachedSps
        val p = cachedPps
        // HEVC csd-0 必须同时具备 VPS + SPS + PPS，避免 API 21~25 老电视 OMX 因缺少 VPS 报错
        if (isHevc) {
            if (v != null && s != null && p != null) {
                val out = ByteArray(v.size + s.size + p.size)
                System.arraycopy(v, 0, out, 0, v.size)
                System.arraycopy(s, 0, out, v.size, s.size)
                System.arraycopy(p, 0, out, v.size + s.size, p.size)
                cachedConfigAnnexB = out
            } else {
                cachedConfigAnnexB = null
            }
        } else if (s != null && p != null) {
            val out = ByteArray(s.size + p.size)
            System.arraycopy(s, 0, out, 0, s.size)
            System.arraycopy(p, 0, out, s.size, p.size)
            cachedConfigAnnexB = out
        } else {
            cachedConfigAnnexB = null
        }
    }

    private fun stopKeepConfig() {
        running.set(false)
        configured = false
        val inW = inputThread
        val outW = outputThread
        inputThread = null
        outputThread = null
        inW?.interrupt()
        outW?.interrupt()
        val cur = Thread.currentThread()
        if (inW != null && inW !== cur) runCatching { inW.join(250) }
        if (outW != null && outW !== cur) runCatching { outW.join(250) }

        synchronized(queueLock) {
            drainAndRecycleQueue()
        }
        codec?.let { mc ->
            runCatching { mc.stop() }
            runCatching { mc.release() }
        }
        codec = null
        currentFps = 0f
        hasRenderedFirstFrame = false
        latestRenderedPtsUs = -1L
    }

    @Synchronized
    fun stop() {
        stopKeepConfig()
        synchronized(configLock) {
            clearCachedConfigLocked()
        }
        bufferPool.clear()
    }

    companion object {
        private const val TAG = "HeyoSyncVideoDec"

        private fun isSoftwareDecoderName(rawName: String): Boolean {
            val name = rawName.lowercase()
            return name.startsWith("omx.google.") ||
                name.startsWith("c2.android.") ||
                name.contains(".sw.") ||
                name.endsWith(".sw")
        }

        /** 检测低内存/老系统电视（API<=23 或 RAM<=1.6GB），防老盒子谎报 4K 导致 ION 内存耗尽崩溃 */
        private fun shouldCapTo1080pForLegacyRam(context: Context): Boolean {
            if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.M) return true
            return runCatching {
                val am = context.getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager
                    ?: return@runCatching false
                if (am.isLowRamDevice) return@runCatching true
                val mi = ActivityManager.MemoryInfo()
                am.getMemoryInfo(mi)
                mi.totalMem in 1L..(1600L * 1024L * 1024L)
            }.getOrDefault(false)
        }

        fun queryHardwareAvcLimits(context: Context): IntArray {
            val cap1080 = shouldCapTo1080pForLegacyRam(context)
            var maxW = 1920
            var maxH = 1080
            var supports4k60 = false
            runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                for (info in list.codecInfos) {
                    if (info.isEncoder || isSoftwareDecoderName(info.name)) continue
                    for (t in info.supportedTypes) {
                        if (t.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true)) {
                            val vc = info.getCapabilitiesForType(t)?.videoCapabilities ?: continue
                            val w = vc.supportedWidths.upper
                            val h = vc.supportedHeights.upper
                            if (w > maxW) maxW = w
                            if (h > maxH) maxH = h
                            if (!cap1080 && w >= 3840 && h >= 2160 &&
                                runCatching { vc.areSizeAndRateSupported(3840, 2160, 59.0) }.getOrDefault(false)
                            ) {
                                supports4k60 = true
                            }
                        }
                    }
                }
            }
            val safeW = maxW.coerceIn(1280, if (cap1080) 1920 else 3840)
            val safeH = maxH.coerceIn(720, if (cap1080) 1080 else 2160)
            val maxBlocksPerSec = when {
                safeW >= 3840 && safeH >= 2160 && supports4k60 -> 1_944_000
                safeW >= 3840 && safeH >= 2160 -> 972_000
                else -> 489_600
            }
            return intArrayOf(safeW, safeH, maxBlocksPerSec)
        }

        /**
         * 探测电视是否具备真正的硬件 HEVC (H.265) 解码器及其最大分辨率/帧率上限；
         * 若老电视仅有软解或无 HEVC，严格返回 null，确保 100% 自动回退 H.264！
         */
        fun queryHardwareHevcLimits(context: Context): IntArray? {
            val cap1080 = shouldCapTo1080pForLegacyRam(context)
            var foundHwHevc = false
            var maxW = 1920
            var maxH = 1080
            var supports4k60 = false
            runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                for (info in list.codecInfos) {
                    if (info.isEncoder || isSoftwareDecoderName(info.name)) continue
                    for (t in info.supportedTypes) {
                        if (t.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true)) {
                            val vc = info.getCapabilitiesForType(t)?.videoCapabilities ?: continue
                            foundHwHevc = true
                            val w = vc.supportedWidths.upper
                            val h = vc.supportedHeights.upper
                            if (w > maxW) maxW = w
                            if (h > maxH) maxH = h
                            if (!cap1080 && w >= 3840 && h >= 2160 &&
                                runCatching { vc.areSizeAndRateSupported(3840, 2160, 59.0) }.getOrDefault(false)
                            ) {
                                supports4k60 = true
                            }
                        }
                    }
                }
            }
            if (!foundHwHevc) return null
            val safeW = maxW.coerceIn(1920, if (cap1080) 1920 else 3840)
            val safeH = maxH.coerceIn(1080, if (cap1080) 1080 else 2160)
            val maxBlocksPerSec = when {
                safeW >= 3840 && safeH >= 2160 && supports4k60 -> 1_944_000
                safeW >= 3840 && safeH >= 2160 -> 972_000
                else -> 489_600
            }
            return intArrayOf(safeW, safeH, maxBlocksPerSec)
        }

        /** 获取设备总物理内存（MB），供自适应点播缓冲与码率上限决策 */
        fun queryTotalRamMb(context: Context): Int {
            return runCatching {
                val am = context.getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager
                    ?: return@runCatching 2048
                val mi = ActivityManager.MemoryInfo()
                am.getMemoryInfo(mi)
                val mb = (mi.totalMem / (1024L * 1024L)).toInt()
                if (mb > 0) mb else 2048
            }.getOrDefault(2048)
        }

        /** 仅针对 < 900 MB 超低内存古董盒子的点播保底阈值（正常 1.5GB/2GB 4K 电视在 Media3 点播下绝不误阉割 4K 硬解能力） */
        private fun isExtremeTinyRamBox(context: Context): Boolean {
            return queryTotalRamMb(context) in 1..899
        }

        /** 探测 Media3 本地影片点播（DirectPlay / VodHls）的真实硬件 H.264 分辨率上限（不受实时投屏 isLowRamDevice 保守限流影响） */
        fun queryVodAvcLimits(context: Context): IntArray {
            val cap1080 = isExtremeTinyRamBox(context)
            var maxW = 1920
            var maxH = 1080
            runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                for (info in list.codecInfos) {
                    if (info.isEncoder || isSoftwareDecoderName(info.name)) continue
                    for (t in info.supportedTypes) {
                        if (t.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true)) {
                            val vc = info.getCapabilitiesForType(t)?.videoCapabilities ?: continue
                            val w = vc.supportedWidths.upper
                            val h = vc.supportedHeights.upper
                            if (w > maxW) maxW = w
                            if (h > maxH) maxH = h
                        }
                    }
                }
            }
            val safeW = maxW.coerceIn(1280, if (cap1080) 1920 else 3840)
            val safeH = maxH.coerceIn(720, if (cap1080) 1080 else 2160)
            return intArrayOf(safeW, safeH)
        }

        /** 探测 Media3 本地影片点播的真实硬件 HEVC 分辨率上限（恢复小米电视 4 等 2GB 4K 电视原生 4K 解码上报） */
        fun queryVodHevcLimits(context: Context): IntArray? {
            val cap1080 = isExtremeTinyRamBox(context)
            var foundHwHevc = false
            var maxW = 1920
            var maxH = 1080
            runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                for (info in list.codecInfos) {
                    if (info.isEncoder || isSoftwareDecoderName(info.name)) continue
                    for (t in info.supportedTypes) {
                        if (t.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true)) {
                            val vc = info.getCapabilitiesForType(t)?.videoCapabilities ?: continue
                            foundHwHevc = true
                            val w = vc.supportedWidths.upper
                            val h = vc.supportedHeights.upper
                            if (w > maxW) maxW = w
                            if (h > maxH) maxH = h
                        }
                    }
                }
            }
            if (!foundHwHevc) return null
            val safeW = maxW.coerceIn(1920, if (cap1080) 1920 else 3840)
            val safeH = maxH.coerceIn(1080, if (cap1080) 1080 else 2160)
            return intArrayOf(safeW, safeH)
        }

        /** 探测 Media3 点播是否具备真正的硬件 HEVC Main10 (10-bit) 解码能力 */
        fun queryVodHevcMain10(context: Context): Boolean {
            if (isExtremeTinyRamBox(context)) return false
            return runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                for (info in list.codecInfos) {
                    if (info.isEncoder || isSoftwareDecoderName(info.name)) continue
                    for (t in info.supportedTypes) {
                        if (t.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true)) {
                            val caps = info.getCapabilitiesForType(t) ?: continue
                            for (pl in caps.profileLevels) {
                                if (pl.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10 ||
                                    pl.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10 ||
                                    pl.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10Plus
                                ) {
                                    return@runCatching true
                                }
                            }
                        }
                    }
                }
                false
            }.getOrDefault(false)
        }

        /** 探测实时低延迟投屏是否具备硬件 HEVC Main10 (10-bit) 解码能力 */
        fun queryHardwareHevcMain10(context: Context): Boolean {
            if (shouldCapTo1080pForLegacyRam(context)) return false
            return queryVodHevcMain10(context)
        }

        /** 探测电视屏幕 + 硬件解码器是否真正支持 HDR10 输出（合法允许 EDID 未报亮度的 -1f/0f，仅拦截明确 <250 nits 假 HDR） */
        @Suppress("DEPRECATION")
        fun queryDisplayHdr10(context: Context): Boolean {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return false
            if (!queryVodHevcMain10(context)) return false
            return runCatching {
                val display: Display? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    runCatching { context.display }.getOrNull()
                } else {
                    null
                } ?: (context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager)?.defaultDisplay
                val caps = display?.hdrCapabilities ?: return@runCatching false
                if (caps.desiredMaxLuminance > 0f && caps.desiredMaxLuminance < 250f) {
                    return@runCatching false
                }
                caps.supportedHdrTypes.any {
                    it == Display.HdrCapabilities.HDR_TYPE_HDR10 ||
                        (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
                            it == Display.HdrCapabilities.HDR_TYPE_HDR10_PLUS)
                }
            }.getOrDefault(false)
        }

        private fun queryHardwareDolbyVisionDecoder(): Boolean {
            return runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                list.codecInfos.any { info ->
                    !info.isEncoder && info.supportedTypes.any {
                        it.equals("video/dolby-vision", ignoreCase = true)
                    }
                }
            }.getOrDefault(false)
        }

        /** 独立探测电视是否同时具备杜比视界解码器与面板输出能力（避免无 DV 授权盒子直推 DV Profile 5 报错） */
        @Suppress("DEPRECATION")
        fun queryDisplayDolbyVision(context: Context): Boolean {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return false
            if (!queryHardwareDolbyVisionDecoder()) return false
            return runCatching {
                val display: Display? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    runCatching { context.display }.getOrNull()
                } else {
                    null
                } ?: (context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager)?.defaultDisplay
                val caps = display?.hdrCapabilities ?: return@runCatching false
                if (caps.desiredMaxLuminance > 0f && caps.desiredMaxLuminance < 250f) {
                    return@runCatching false
                }
                caps.supportedHdrTypes.any { it == Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION }
            }.getOrDefault(false)
        }

        /** 真实扫描电视系统 MediaCodecList 支持的音频解码格式并合并可选 FFmpeg 音频扩展；
         *  未集成 FFmpeg 音频扩展时对国产电视常见的受限 OMX DTS/TrueHD 采取保守策略，防止放行直推后无声或 AudioTrack 崩溃 */
        fun querySupportedAudioCodecs(ffmpegAudioAvailable: Boolean): List<String> {
            val supported = linkedSetOf("lpcm", "aac", "mp3", "pcm")
            if (ffmpegAudioAvailable) {
                supported.addAll(listOf("ac3", "eac3", "dts", "dca", "flac", "vorbis", "opus"))
            }
            runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                for (info in list.codecInfos) {
                    if (info.isEncoder) continue
                    val nameLower = info.name.lowercase()
                    // 排除仅占位或受限的第三方/厂商直通假解码器
                    val isLikelyPassthroughStub =
                        nameLower.contains("passthrough") || nameLower.contains("raw")
                    if (isLikelyPassthroughStub) continue
                    for (rawType in info.supportedTypes) {
                        val lowerType = rawType.lowercase()
                        val maxCh = runCatching {
                            info.getCapabilitiesForType(rawType).audioCapabilities?.maxInputChannelCount ?: 0
                        }.getOrDefault(0)
                        when (lowerType) {
                            "audio/ac3" -> if (maxCh >= 2) supported.add("ac3")
                            "audio/eac3", "audio/eac3-joc" -> if (maxCh >= 2) supported.add("eac3")
                            "audio/flac" -> supported.add("flac")
                            "audio/opus" -> supported.add("opus")
                            "audio/vorbis" -> supported.add("vorbis")
                            "audio/vnd.dts", "audio/vnd.dts.hd", "audio/dts" -> {
                                if (ffmpegAudioAvailable) {
                                    supported.add("dts")
                                    supported.add("dca")
                                }
                            }
                            // LGPL FFmpeg 音频扩展不编入 TrueHD/MLP，绝不借 ffmpegAudioAvailable 盲信放行
                        }
                    }
                }
            }
            return supported.toList()
        }

        private fun copyWith4ByteStartCode(src: ByteArray, offset: Int, len: Int): ByteArray {
            val out = ByteArray(len + 4)
            out[3] = 1
            System.arraycopy(src, offset, out, 4, len)
            return out
        }

        private fun withAnnexBStartCode(nal: ByteArray): ByteArray {
            if (nal.size >= 4 && nal[0] == 0.toByte() && nal[1] == 0.toByte() &&
                nal[2] == 0.toByte() && nal[3] == 1.toByte()
            ) {
                return nal.copyOf()
            }
            if (nal.size >= 3 && nal[0] == 0.toByte() && nal[1] == 0.toByte() && nal[2] == 1.toByte()) {
                return copyWith4ByteStartCode(nal, 3, nal.size - 3)
            }
            return copyWith4ByteStartCode(nal, 0, nal.size)
        }
    }
}
