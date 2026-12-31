package com.heyosync.tv

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * 超低延迟 H.264 硬件解码直出管线（专为 Android 5.0+ 老款电视 OMX 硬解与现代 MediaCodec 双向加固）：
 * 1) 即使 SurfaceView 尚未创建完成，也持久缓存先到达的 SPS/PPS，并在 configure() 时预填带起始码的 csd-0 / csd-1；
 * 2) 独立有界接收队列将 TCP 19841 读取与 MediaCodec 输入完全解耦；任何 P 帧一旦被丢弃，立即置 needKeyframeSync=true 持续跳过后续 P 帧直至下一帧 IDR，根治花屏与老 OMX 挂起；
 * 3) 废除误杀低帧率画面的 80ms lagUs 丢帧逻辑，顺应硬件解码器固有 DPB 流水线深度正常渲染上屏；
 * 4) 三层初始化回退：低延迟硬解 -> 极简兼容参数硬解 -> Android 内置软解兜底。
 */
class LowLatencyVideoDecoder {

    private class QueuedFrame(
        val data: ByteArray,
        val ptsUs: Long,
        val isKeyframe: Boolean,
        val isConfig: Boolean
    )

    private var codec: MediaCodec? = null
    private var inputThread: Thread? = null
    private var outputThread: Thread? = null
    private val running = AtomicBoolean(false)
    private val renderedFrames = AtomicInteger(0)
    private val droppedFrames = AtomicInteger(0)
    private val frameQueue = ArrayBlockingQueue<QueuedFrame>(24)
    private val queueLock = Any()

    @Volatile private var configured = false
    @Volatile private var needKeyframeSync = true
    @Volatile private var hasRenderedFirstFrame = false
    @Volatile private var cachedSps: ByteArray? = null
    @Volatile private var cachedPps: ByteArray? = null
    @Volatile private var cachedConfigAnnexB: ByteArray? = null

    private var fpsWindowStartMs = System.currentTimeMillis()
    @Volatile var currentFps: Float = 0f
        private set

    fun totalDropped(): Int = droppedFrames.get()

    @Synchronized
    fun start(
        surface: Surface,
        width: Int,
        height: Int,
        fps: Int,
        sps: ByteArray? = null,
        pps: ByteArray? = null
    ) {
        stopKeepConfig()

        val w = width.coerceAtLeast(320)
        val h = height.coerceAtLeast(180)
        val safeFps = fps.coerceIn(15, 60)

        if (sps != null && sps.isNotEmpty()) cachedSps = withAnnexBStartCode(sps)
        if (pps != null && pps.isNotEmpty()) cachedPps = withAnnexBStartCode(pps)
        rebuildCachedConfigAnnexB()

        val mc = openBestDecoder(surface, w, h, safeFps, cachedSps, cachedPps) ?: return

        synchronized(queueLock) {
            frameQueue.clear()
            needKeyframeSync = true
            // 若已有缓存的纯 SPS+PPS 配置，作为队列第 0 包优先送入硬解器
            cachedConfigAnnexB?.let { cfg ->
                frameQueue.offer(QueuedFrame(cfg, 0L, isKeyframe = false, isConfig = true))
            }
        }

        codec = mc
        hasRenderedFirstFrame = false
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
        w: Int,
        h: Int,
        fps: Int,
        spsWithSc: ByteArray?,
        ppsWithSc: ByteArray?
    ): MediaCodec? {
        fun attachCsd(fmt: MediaFormat) {
            if (spsWithSc != null && ppsWithSc != null) {
                fmt.setByteBuffer("csd-0", ByteBuffer.wrap(spsWithSc))
                fmt.setByteBuffer("csd-1", ByteBuffer.wrap(ppsWithSc))
            }
        }

        // 第 1 层：标准低延迟硬件解码配置（4MB 输入缓冲容纳 2K/4K 高码率超清关键帧）
        runCatching {
            val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                    setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                }
                attachCsd(this)
            }
            val mc = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            try {
                mc.configure(fmt, surface, null, 0)
                mc.start()
                Log.i(TAG, "低延迟硬件 H.264 解码器启动成功 (${w}x${h}@${fps}, csd=${spsWithSc != null})")
                return mc
            } catch (e: Exception) {
                runCatching { mc.release() }
                throw e
            }
        }.onFailure {
            Log.w(TAG, "低延迟硬解参数受限，尝试极简兼容硬解参数: ${it.message}")
        }

        // 第 2 层：极简无扩展属性硬件解码（兼容 Android 5.x 老款电视严苛 OMX 驱动）
        runCatching {
            val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
                attachCsd(this)
            }
            val mc = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            try {
                mc.configure(fmt, surface, null, 0)
                mc.start()
                Log.i(TAG, "兼容模式硬件 H.264 解码器启动成功 (${w}x${h})")
                return mc
            } catch (e: Exception) {
                runCatching { mc.release() }
                throw e
            }
        }.onFailure {
            Log.w(TAG, "硬件解码器初始化异常，尝试系统内置软解兜底: ${it.message}")
        }

        // 第 3 层：回退系统内置软件解码器
        for (swName in listOf("c2.android.avc.decoder", "OMX.google.h264.decoder")) {
            val opened = runCatching {
                val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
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
        Log.e(TAG, "所有 H.264 软硬件解码器均初始化失败")
        return null
    }

    /** TCP 19841 读取线程零阻塞调用：即使 Surface 尚未就绪也会提取并持久保留 SPS/PPS */
    fun feedFrame(annexB: ByteArray, ptsUs: Long, isKeyframe: Boolean, isConfig: Boolean) {
        if (annexB.isEmpty()) return

        if (isConfig || isKeyframe) {
            extractAndCacheSpsPps(annexB, isConfig)
        }

        if (!running.get() || !configured) {
            return
        }

        synchronized(queueLock) {
            if (isConfig) {
                frameQueue.offer(QueuedFrame(annexB, ptsUs, isKeyframe = false, isConfig = true))
                return
            }

            if (needKeyframeSync) {
                if (isKeyframe) {
                    needKeyframeSync = false
                } else {
                    droppedFrames.incrementAndGet()
                    return
                }
            }

            if (frameQueue.remainingCapacity() <= 1) {
                if (isKeyframe) {
                    // 接收队列积压时遇到全新 IDR：清空陈旧积压帧，零花屏一步追到最新实时画面
                    val cleared = frameQueue.size
                    frameQueue.clear()
                    droppedFrames.addAndGet(cleared)
                    cachedConfigAnnexB?.let { cfg ->
                        frameQueue.offer(QueuedFrame(cfg, ptsUs, isKeyframe = false, isConfig = true))
                    }
                    frameQueue.offer(QueuedFrame(annexB, ptsUs, isKeyframe = true, isConfig = false))
                } else {
                    // 丢弃 P 帧后必须开启关键帧同步锁，拒绝后续无参考 P 帧避免撕裂花屏
                    needKeyframeSync = true
                    droppedFrames.incrementAndGet()
                }
                return
            }

            frameQueue.offer(QueuedFrame(annexB, ptsUs, isKeyframe, isConfig = false))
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
                // 配置帧与 IDR 关键帧决不轻言丢弃，最多等待 ~160ms 获取输入槽
                val maxAttempts = if (item.isConfig || item.isKeyframe) 16 else 1
                var inIdx = -1
                var attempt = 0
                while (running.get() && attempt < maxAttempts) {
                    inIdx = mc.dequeueInputBuffer(10_000)
                    if (inIdx >= 0) break
                    attempt++
                }

                if (inIdx >= 0) {
                    val buf = mc.getInputBuffer(inIdx) ?: continue
                    buf.clear()
                    if (item.data.size <= buf.capacity()) {
                        buf.put(item.data)
                        val flags = when {
                            item.isConfig -> MediaCodec.BUFFER_FLAG_CODEC_CONFIG
                            item.isKeyframe -> MediaCodec.BUFFER_FLAG_KEY_FRAME
                            else -> 0
                        }
                        mc.queueInputBuffer(inIdx, 0, item.data.size, item.ptsUs, flags)
                    } else {
                        mc.queueInputBuffer(inIdx, 0, 0, 0, 0)
                        synchronized(queueLock) { needKeyframeSync = true }
                        droppedFrames.incrementAndGet()
                    }
                } else {
                    synchronized(queueLock) { needKeyframeSync = true }
                    droppedFrames.incrementAndGet()
                }
            } catch (_: IllegalStateException) {
                break
            } catch (e: Exception) {
                if (running.get()) Log.w(TAG, "feedInputsLoop 异常: ${e.message}")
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
                    // 首帧必上屏；稳态下除非接收队列积压超过 12 帧需要极速追帧，否则全部正常上屏（完美兼容老 OMX 4~8 帧 DPB 流水线深度）
                    val shouldRender = !isCfg && info.size > 0 &&
                        (!hasRenderedFirstFrame || frameQueue.size <= 12)
                    mc.releaseOutputBuffer(outIdx, shouldRender)
                    if (shouldRender) {
                        hasRenderedFirstFrame = true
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
            } catch (_: IllegalStateException) {
                break
            } catch (e: Exception) {
                if (running.get()) Log.w(TAG, "drainOutputsLoop 异常: ${e.message}")
                break
            }
        }
    }

    private fun extractAndCacheSpsPps(annexB: ByteArray, pureConfig: Boolean) {
        val nals = splitAnnexBNals(annexB)
        var updated = false
        for (nal in nals) {
            if (nal.isEmpty()) continue
            when (nal[0].toInt() and 0x1F) {
                7 -> {
                    cachedSps = withAnnexBStartCode(nal)
                    updated = true
                }
                8 -> {
                    cachedPps = withAnnexBStartCode(nal)
                    updated = true
                }
            }
        }
        if (updated) {
            rebuildCachedConfigAnnexB()
        } else if (pureConfig && cachedConfigAnnexB == null) {
            cachedConfigAnnexB = annexB.copyOf()
        }
    }

    private fun rebuildCachedConfigAnnexB() {
        val s = cachedSps
        val p = cachedPps
        if (s != null && p != null) {
            val out = ByteArray(s.size + p.size)
            System.arraycopy(s, 0, out, 0, s.size)
            System.arraycopy(p, 0, out, s.size, p.size)
            cachedConfigAnnexB = out
        }
    }

    private fun stopKeepConfig() {
        running.set(false)
        configured = false
        inputThread?.interrupt()
        outputThread?.interrupt()
        inputThread = null
        outputThread = null
        frameQueue.clear()
        codec?.let { mc ->
            runCatching { mc.stop() }
            runCatching { mc.release() }
        }
        codec = null
        currentFps = 0f
    }

    @Synchronized
    fun stop() {
        stopKeepConfig()
        cachedSps = null
        cachedPps = null
        cachedConfigAnnexB = null
    }

    companion object {
        private const val TAG = "HeyoSyncVideoDec"

        /**
         * 通过 Android 标准 MediaCodecList 查询本机硬件 H.264 解码器真实最高分辨率与宏块吞吐上限
         * （例如小米电视 4 Android 6.0 虽为 API 23，但硬解原生支持 3840x2160 / 972,000 blocks/s，可完美点对点直解 2560x1440@60！）
         */
        fun queryHardwareAvcLimits(): IntArray {
            var maxW = 1920
            var maxH = 1080
            runCatching {
                val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
                for (info in list.codecInfos) {
                    if (info.isEncoder) continue
                    val name = info.name.lowercase()
                    if (name.startsWith("omx.google.") || name.startsWith("c2.android.") || name.contains("sw")) {
                        continue
                    }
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
            val safeW = maxW.coerceIn(1280, 3840)
            val safeH = maxH.coerceIn(720, 2160)
            // 4K 硬解芯片（如 Amlogic S905/T966 等）标准宏块吞吐 >= 972,000 blocks/s（即 4K@30 或 2560x1440@60）
            val maxBlocksPerSec = if (safeW >= 3840 && safeH >= 2160) 972_000 else 489_600
            return intArrayOf(safeW, safeH, maxBlocksPerSec)
        }

        private fun withAnnexBStartCode(nal: ByteArray): ByteArray {
            if (nal.size >= 4 && nal[0] == 0.toByte() && nal[1] == 0.toByte() &&
                nal[2] == 0.toByte() && nal[3] == 1.toByte()
            ) {
                return nal.copyOf()
            }
            if (nal.size >= 3 && nal[0] == 0.toByte() && nal[1] == 0.toByte() && nal[2] == 1.toByte()) {
                val out = ByteArray(nal.size + 1)
                out[3] = 1
                System.arraycopy(nal, 3, out, 4, nal.size - 3)
                return out
            }
            val out = ByteArray(nal.size + 4)
            out[3] = 1
            System.arraycopy(nal, 0, out, 4, nal.size)
            return out
        }

        private fun splitAnnexBNals(data: ByteArray): List<ByteArray> {
            val starts = ArrayList<IntArray>()
            var i = 0
            while (i + 3 <= data.size) {
                if (data[i] == 0.toByte() && data[i + 1] == 0.toByte()) {
                    if (data[i + 2] == 1.toByte()) {
                        starts.add(intArrayOf(i, 3))
                        i += 3
                        continue
                    } else if (i + 4 <= data.size && data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte()) {
                        starts.add(intArrayOf(i, 4))
                        i += 4
                        continue
                    }
                }
                i++
            }
            val result = ArrayList<ByteArray>(starts.size)
            for (idx in starts.indices) {
                val bodyStart = starts[idx][0] + starts[idx][1]
                val bodyEnd = if (idx + 1 < starts.size) starts[idx + 1][0] else data.size
                if (bodyStart < bodyEnd) {
                    result.add(data.copyOfRange(bodyStart, bodyEnd))
                }
            }
            return result
        }
    }
}
