# 保留反射挂载 LGPL FFmpeg 音频扩展入口（业务包交由 R8 全量内联与无用代码裁剪）
-keep class androidx.media3.decoder.ffmpeg.** { *; }
-dontwarn androidx.media3.decoder.ffmpeg.**

-keepclassmembers class * extends androidx.media3.exoplayer.audio.DecoderAudioRenderer {
    public <init>(...);
}
