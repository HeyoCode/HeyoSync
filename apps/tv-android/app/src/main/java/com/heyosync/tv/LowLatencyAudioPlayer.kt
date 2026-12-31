package com.heyosync.tv

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean

/**
 * 低延迟 AAC-LC 音频解码播放管线（MediaCodec 解码 ADTS/Raw AAC + AudioTrack LOW_LATENCY 输出）
 */
class LowLatencyAudioPlayer {
    private var codec: MediaCodec? = null
    private var audioTrack: AudioTrack? = null
    private var outThread: Thread? = null
    private val running = AtomicBoolean(false)
    @Volatile var muted: Boolean = false

    @Synchronized
    fun start(sampleRate: Int = 48_000, channels: Int = 2) {
        stop()
        val sr = sampleRate.coerceAtLeast(8000)
        val ch = channels.coerceIn(1, 2)
        val chMask = if (ch == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO

        val minBuf = AudioTrack.getMinBufferSize(sr, chMask, AudioFormat.ENCODING_PCM_16BIT)
            .coerceAtLeast(4096)

        val audioAttrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
            .build()
        val audioFmt = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(sr)
            .setChannelMask(chMask)
            .build()

        // Android 6.0+ (API 23+) 使用 AudioTrack.Builder；Android 5.0/5.1 (API 21~22) 走标准 API 21 构造器
        val track = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            val trackBuilder = AudioTrack.Builder()
                .setAudioAttributes(audioAttrs)
                .setAudioFormat(audioFmt)
                .setBufferSizeInBytes(minBuf * 2)
                .setTransferMode(AudioTrack.MODE_STREAM)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                trackBuilder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            }
            trackBuilder.build()
        } else {
            AudioTrack(
                audioAttrs,
                audioFmt,
                minBuf * 2,
                AudioTrack.MODE_STREAM,
                AudioManager.AUDIO_SESSION_ID_GENERATE
            )
        }
        if (track.state != AudioTrack.STATE_INITIALIZED) {
            runCatching { track.release() }
            throw IllegalStateException("AudioTrack 未能初始化 (state=${track.state})")
        }
        track.play()

        // 构造 ISO 14496-3 AudioSpecificConfig (AAC-LC, 48kHz=3, 2ch=2 => 0x11 0x90)
        val freqIdx = when (sr) {
            96_000 -> 0; 88_200 -> 1; 64_000 -> 2; 48_000 -> 3; 44_100 -> 4
            32_000 -> 5; 24_000 -> 6; 22_050 -> 7; 16_000 -> 8; else -> 3
        }
        val ascBits = (2 shl 11) or (freqIdx shl 7) or (ch shl 3)
        val csd0 = byteArrayOf(((ascBits shr 8) and 0xFF).toByte(), (ascBits and 0xFF).toByte())

        val fmt = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, sr, ch).apply {
            setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
            setInteger(MediaFormat.KEY_IS_ADTS, 0)
            setByteBuffer("csd-0", ByteBuffer.wrap(csd0))
        }

        val mc = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
        mc.configure(fmt, null, null, 0)
        mc.start()

        audioTrack = track
        codec = mc
        running.set(true)

        outThread = Thread({ drainPcm(mc, track) }, "heyosync-audio-out").apply {
            isDaemon = true
            start()
        }
    }

    /** 接收带 7 字节 ADTS 头或裸 AAC-LC 帧并送入解码器 */
    fun feedAacFrame(frame: ByteArray, ptsUs: Long) {
        if (!running.get() || frame.isEmpty()) return
        val mc = codec ?: return
        // 自动剥离 7 字节 ADTS 头（若存在 0xFFF syncword）
        val offset = if (frame.size > 7 &&
            (frame[0].toInt() and 0xFF) == 0xFF &&
            (frame[1].toInt() and 0xF0) == 0xF0
        ) 7 else 0
        val payloadLen = frame.size - offset
        if (payloadLen <= 0) return

        try {
            // 非阻塞入队（0us）：绝不允许音频解码器繁忙阻塞 TCP 19841 视频读取线程！
            val inIdx = mc.dequeueInputBuffer(0)
            if (inIdx >= 0) {
                val buf = mc.getInputBuffer(inIdx) ?: return
                buf.clear()
                if (payloadLen <= buf.capacity()) {
                    buf.put(frame, offset, payloadLen)
                    mc.queueInputBuffer(inIdx, 0, payloadLen, ptsUs, 0)
                } else {
                    mc.queueInputBuffer(inIdx, 0, 0, 0, 0)
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "feedAacFrame 异常: ${e.message}")
        }
    }

    private fun drainPcm(mc: MediaCodec, track: AudioTrack) {
        val info = MediaCodec.BufferInfo()
        var scratch = ByteArray(8192)
        while (running.get()) {
            try {
                val outIdx = mc.dequeueOutputBuffer(info, 15_000)
                if (outIdx >= 0) {
                    val outBuf = mc.getOutputBuffer(outIdx)
                    if (outBuf != null && info.size > 0 && !muted) {
                        if (scratch.size < info.size) scratch = ByteArray(info.size)
                        outBuf.position(info.offset)
                        outBuf.get(scratch, 0, info.size)
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                            track.write(scratch, 0, info.size, AudioTrack.WRITE_BLOCKING)
                        } else {
                            track.write(scratch, 0, info.size)
                        }
                    }
                    mc.releaseOutputBuffer(outIdx, false)
                }
            } catch (_: IllegalStateException) {
                break
            } catch (e: Exception) {
                if (running.get()) Log.w(TAG, "drainPcm 异常: ${e.message}")
                break
            }
        }
    }

    @Synchronized
    fun stop() {
        running.set(false)
        outThread?.interrupt()
        outThread = null
        codec?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        codec = null
        audioTrack?.let {
            runCatching { it.pause() }
            runCatching { it.flush() }
            runCatching { it.release() }
        }
        audioTrack = null
    }

    companion object {
        private const val TAG = "HeyoSyncAudioDec"
    }
}
