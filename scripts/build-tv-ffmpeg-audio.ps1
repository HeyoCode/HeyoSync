<#
.SYNOPSIS
  构建严格 LGPL 2.1 合规的裁剪版 AndroidX Media3 FFmpeg 音频软解动态库（仅解码音频，禁 GPL/nonfree，仅双 ARM ABI）。

.DESCRIPTION
  本脚本遵循 HeyoSync 许可合规红线：
  1) 强制不启用 --enable-gpl 与 --enable-nonfree，动态链接 libffmpegJNI.so；
  2) 仅编译音频解码器：ac3, eac3, dca(DTS), flac, vorbis, opus, mp3, aac, pcm_s16le, pcm_s24le, pcm_s32le；
  3) 仅产出 armeabi-v7a 与 arm64-v8a 双 ARM ABI，防止 APK 膨胀；
  4) 编译完成后把 AAR 复制到 apps/tv-android/app/libs/ 供 Gradle 自动集成。

  前置依赖：Android NDK (r26b+) + WSL/Linux 或 MSYS2 bash 工具链（用于运行 FFmpeg configure）。
#>
param(
    [string]$Media3Tag = "1.4.1",
    [string]$FfmpegTag = "n6.1.1",
    [string]$WorkDir = "$PSScriptRoot\..\.build-ffmpeg-audio"
)

$ErrorActionPreference = "Stop"

$EnabledDecoders = @(
    "ac3", "eac3", "dca", "flac", "vorbis", "opus", "mp3", "aac",
    "pcm_s16le", "pcm_s24le", "pcm_s32le"
)

Write-Host "=== HeyoSync LGPL 2.1 Media3 FFmpeg 音频扩展构建脚本 ===" -ForegroundColor Cyan
Write-Host "仅启用解码器: $($EnabledDecoders -join ', ')"
Write-Host "合规门禁: --disable-gpl --disable-nonfree --enable-shared (LGPL 2.1)"

if (-not $env:ANDROID_NDK_HOME) {
    $ndkCandidates = Get-ChildItem "$env:ANDROID_HOME\ndk" -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending
    if ($ndkCandidates) {
        $env:ANDROID_NDK_HOME = $ndkCandidates[0].FullName
        Write-Host "已自动定位 NDK: $env:ANDROID_NDK_HOME"
    } else {
        throw "未检测到 Android NDK，请先执行: sdkmanager 'ndk;26.3.11579264'"
    }
}

$wslCheck = Get-Command wsl.exe -ErrorAction SilentlyContinue
if (-not $wslCheck) {
    throw "FFmpeg 交叉编译需在 WSL2/Linux 环境执行 configure，请安装 WSL 或在 Linux CI 中运行构建。"
}

New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
$decArg = ($EnabledDecoders -join " ")
$buildSh = @"
#!/usr/bin/env bash
set -euo pipefail
WORK="$((wsl.exe wslpath -a $WorkDir).Trim())"
NDK="$((wsl.exe wslpath -a $env:ANDROID_NDK_HOME).Trim())"
mkdir -p "\$WORK" && cd "\$WORK"

if [ ! -d media3 ]; then
  git clone --depth 1 --branch "$Media3Tag" https://github.com/androidx/media.git media3
fi
FFMPEG_MODULE_PATH="\$WORK/media3/libraries/decoder_ffmpeg/src/main"
cd "\$FFMPEG_MODULE_PATH/jni"
if [ ! -d ffmpeg ]; then
  git clone --depth 1 --branch "$FfmpegTag" https://git.ffmpeg.org/ffmpeg.git ffmpeg
fi

# 严格 LGPL 2.1 裁剪参数（仅 armeabi-v7a + arm64-v8a，严禁 --enable-gpl / --enable-nonfree；NDK API 21 对齐 minSdk = 21）
export COMMON_OPTIONS="--disable-gpl --disable-nonfree --disable-programs --disable-doc --disable-avdevice --disable-avformat --disable-postproc --disable-avfilter --disable-network --disable-everything --enable-swresample --enable-shared"
./build_ffmpeg.sh "\$FFMPEG_MODULE_PATH" "\$NDK" linux-x86_64 21 $decArg

cd "\$WORK/media3"
./gradlew :lib-decoder-ffmpeg:assembleRelease
"@

$shFile = Join-Path $WorkDir "build_lgpl_audio.sh"
[System.IO.File]::WriteAllText($shFile, ($buildSh -replace "`r`n", "`n"), (New-Object System.Text.UTF8Encoding($false)))

Write-Host "正在调用 WSL 执行 LGPL 裁剪版 FFmpeg 音频扩展构建..."
wsl.exe bash ((wsl.exe wslpath -a $shFile).Trim())

$aar = Get-ChildItem "$WorkDir\media3\libraries\decoder_ffmpeg\buildout\outputs\aar\*-release.aar" -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $aar) {
    throw "未找到编译产出的 media3-decoder-ffmpeg release AAR"
}

$targetLibs = Join-Path $PSScriptRoot "..\apps\tv-android\app\libs"
New-Item -ItemType Directory -Force -Path $targetLibs | Out-Null
Copy-Item -Force $aar.FullName (Join-Path $targetLibs "media3-decoder-ffmpeg-lgpl-release.aar")
Write-Host "构建成功！已同步至 apps/tv-android/app/libs/media3-decoder-ffmpeg-lgpl-release.aar" -ForegroundColor Green
