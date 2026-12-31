<#
.SYNOPSIS
  构建双 ARM ABI Release 版 HeyoSync TV APK，断言体积 <= 14 MB，并同步至桌面端内嵌资源目录。
#>
param(
    [int]$MaxApkSizeMB = 14
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path "$PSScriptRoot\.."
$TvDir = Join-Path $RepoRoot "apps\tv-android"
$OutApk = Join-Path $TvDir "app\build\outputs\apk\release\app-release.apk"
$EmbedDir = Join-Path $RepoRoot "apps\desktop\src-tauri\resources"
$EmbedApk = Join-Path $EmbedDir "heyosync-tv.apk"

# 优先使用环境变量指定的 gradle，其次系统 gradle，最后回退至工程 gradlew.bat
$GradleCmd = $env:HEYOSYNC_GRADLE_BIN
if (-not $GradleCmd -or -not (Test-Path $GradleCmd)) {
    $GradleCmd = Get-Command gradle -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
}
if (-not $GradleCmd) {
    $GradleCmd = Join-Path $TvDir "gradlew.bat"
}

Write-Host "=== 正在构建 HeyoSync TV Release APK（仅 armeabi-v7a + arm64-v8a + R8）===" -ForegroundColor Cyan
& $GradleCmd -p $TvDir assembleRelease
if ($LASTEXITCODE -ne 0) {
    throw "Android TV APK 构建失败（退出码 $LASTEXITCODE）"
}

if (-not (Test-Path $OutApk)) {
    throw "未找到构建产物: $OutApk"
}

$SizeBytes = (Get-Item $OutApk).Length
$SizeMB = [math]::Round($SizeBytes / 1MB, 2)
Write-Host "构建产物: $OutApk ($SizeMB MB / $SizeBytes bytes)" -ForegroundColor Green

if ($SizeBytes -gt ($MaxApkSizeMB * 1MB)) {
    throw "体积门禁拦截：TV APK 为 $SizeMB MB，超出硬性红线 $MaxApkSizeMB MB！"
}

New-Item -ItemType Directory -Force -Path $EmbedDir | Out-Null
Copy-Item -Force $OutApk $EmbedApk
$Hash = (Get-FileHash -Algorithm SHA256 $EmbedApk).Hash.ToLower()
Write-Host "已内嵌至: $EmbedApk" -ForegroundColor Green
Write-Host "SHA-256 : $Hash"
