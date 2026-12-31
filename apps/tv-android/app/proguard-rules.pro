# 保留 HeyoSync 私有协议与反射挂载 LGPL FFmpeg 音频扩展入口
-keep class androidx.media3.decoder.ffmpeg.** { *; }
-dontwarn androidx.media3.decoder.ffmpeg.**

-keepclassmembers class * extends androidx.media3.exoplayer.audio.DecoderAudioRenderer {
    public <init>(...);
}
-keep class com.heyosync.tv.** { *; }
