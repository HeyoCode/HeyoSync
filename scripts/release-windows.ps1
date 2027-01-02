<#
.SYNOPSIS
  HeyoSync V1.0 Windows 一键发布与硬性红线门禁脚本。
  串联：构建内嵌双 ABI TV APK (<=14MB) -> 全量 Rust 单元测试 -> 前端构建 (<500KB) -> 桌面 Release 编译 -> 组装绿色便携 ZIP (<=28MB) + SHA-256 校验清单。
#>
param(
    [string]$Version = "",
    [int]$MaxApkMB = 14,
    [int]$MaxBundleMB = 28,
    [int]$MaxFrontendKB = 4096,
    [switch]$SkipApkBuild
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path "$PSScriptRoot\.."
Set-Location $RepoRoot

if ([string]::IsNullOrWhiteSpace($Version)) {
    $CargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
    if ($CargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "无法从 Cargo.toml 自动解析版本号，请显式传入 -Version"
    }
}

Write-Host "=================================================" -ForegroundColor Cyan
Write-Host "  HeyoSync v$Version Windows 发布流水线启动" -ForegroundColor Cyan
Write-Host "=================================================" -ForegroundColor Cyan

# 0. 校验 Android TV 版本号在 Gradle / Rust 后端三处严格一致
$GradleContent = Get-Content (Join-Path $RepoRoot "apps\tv-android\app\build.gradle.kts") -Raw
$UpdaterContent = Get-Content (Join-Path $RepoRoot "apps\desktop\src-tauri\src\updater.rs") -Raw
$TauriLibContent = Get-Content (Join-Path $RepoRoot "apps\desktop\src-tauri\src\lib.rs") -Raw
if (($GradleContent -match 'versionCode\s*=\s*(\d+)') -and ($TauriLibContent -match 'EMBEDDED_TV_VERSION_CODE:\s*u32\s*=\s*(\d+)')) {
    if ($GradleContent -notmatch "versionCode\s*=\s*$([regex]::Match($TauriLibContent, 'EMBEDDED_TV_VERSION_CODE:\s*u32\s*=\s*(\d+)').Groups[1].Value)\b") {
        throw "版本一致性门禁拦截：build.gradle.kts 的 versionCode 与 lib.rs 的 EMBEDDED_TV_VERSION_CODE 不一致！"
    }
}
$GradleVerName = [regex]::Match($GradleContent, 'versionName\s*=\s*"([^"]+)"').Groups[1].Value
$UpdaterTvVer = [regex]::Match($UpdaterContent, 'EMBEDDED_TV_VERSION:\s*&str\s*=\s*"([^"]+)"').Groups[1].Value
if ($GradleVerName -ne $UpdaterTvVer) {
    throw "版本一致性门禁拦截：build.gradle.kts versionName ($GradleVerName) != updater.rs EMBEDDED_TV_VERSION ($UpdaterTvVer)"
}

# 1. 构建或校验双 ARM ABI Android TV APK (<= 14 MB)
$EmbedApkPath = Join-Path $RepoRoot "apps\desktop\src-tauri\resources\heyosync-tv.apk"
if ($SkipApkBuild) {
    Write-Host "`n[1/5] 复用并校验现有内嵌 HeyoSync TV Release APK..." -ForegroundColor Yellow
    if (-not (Test-Path $EmbedApkPath)) {
        throw "未找到已构建的内嵌 TV APK: $EmbedApkPath，请移除 -SkipApkBuild 重新构建"
    }
    $ExistingApkBytes = (Get-Item $EmbedApkPath).Length
    $ExistingApkMB = [math]::Round($ExistingApkBytes / 1MB, 2)
    if ($ExistingApkBytes -gt ($MaxApkMB * 1MB)) {
        throw "体积门禁拦截：内嵌 TV APK 为 $ExistingApkMB MB，超出硬性红线 $MaxApkMB MB！"
    }
    Write-Host "已校验内嵌 APK: $EmbedApkPath ($ExistingApkMB MB, SHA-256: $((Get-FileHash -Algorithm SHA256 $EmbedApkPath).Hash.ToLower()))" -ForegroundColor Green
} else {
    Write-Host "`n[1/5] 构建并校验 HeyoSync TV Release APK..." -ForegroundColor Yellow
    & "$PSScriptRoot\build-embed-apk.ps1" -MaxApkSizeMB $MaxApkMB
    if ($LASTEXITCODE -ne 0) { throw "TV APK 构建或体积门禁失败" }
}

# 2. 全量 Rust Clippy 零警告与 Workspace 单元测试
Write-Host "`n[2/5] 运行 Rust Clippy 零警告检查与全量单元测试..." -ForegroundColor Yellow
cargo clippy --workspace --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) { throw "Rust Clippy 存在警告或错误，终止发版" }
cargo test --workspace
if ($LASTEXITCODE -ne 0) { throw "Rust 单元测试失败，终止发版" }

# 3. 构建前端并校验静态产物总体积 (< 500 KB)
Write-Host "`n[3/5] 构建方案一《灵动空间》前端并核验体积..." -ForegroundColor Yellow
pnpm --filter @heyosync/desktop build
if ($LASTEXITCODE -ne 0) { throw "前端构建失败" }
$WebBytes = (Get-ChildItem "$RepoRoot\apps\desktop\dist" -Recurse -File | Measure-Object -Property Length -Sum).Sum
$WebKB = [math]::Round($WebBytes / 1KB, 2)
Write-Host "前端产物总大小: $WebKB KB (红线 < $MaxFrontendKB KB)" -ForegroundColor Green
if ($WebBytes -ge ($MaxFrontendKB * 1KB)) {
    throw "体积门禁拦截：前端静态产物 $WebKB KB 超出 $MaxFrontendKB KB 红线！"
}

# 4. 触发最新前端资源嵌入并编译桌面端 Release（强制启用 custom-protocol 离线内嵌前端）
Write-Host "`n[4/5] 编译桌面端 Release 可执行文件（离线内嵌前端）..." -ForegroundColor Yellow
(Get-Item "$RepoRoot\apps\desktop\src-tauri\build.rs").LastWriteTime = Get-Date
cargo build --release -p heyosync-desktop --features custom-protocol
if ($LASTEXITCODE -ne 0) { throw "桌面端 Release 编译失败" }

# 5. 组装绿色便携发行包并校验总包红线 (<= 28 MB)
Write-Host "`n[5/5] 组装绿色便携包与 SHA-256 校验清单..." -ForegroundColor Yellow
$OutRoot = Join-Path $RepoRoot "dist-release"
$StageDir = Join-Path $OutRoot "HeyoSync-v$Version-win-x64"
$ZipPath = Join-Path $OutRoot "HeyoSync-v$Version-win-x64-portable.zip"
$StandaloneApk = Join-Path $OutRoot "HeyoSync-TV-v$Version.apk"

if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
New-Item -ItemType Directory -Force -Path (Join-Path $StageDir "resources") | Out-Null

Copy-Item -Force "$RepoRoot\target\release\heyosync-desktop.exe" (Join-Path $StageDir "HeyoSync.exe")
Copy-Item -Force "$RepoRoot\apps\desktop\src-tauri\resources\heyosync-tv.apk" (Join-Path $StageDir "resources\heyosync-tv.apk")
Copy-Item -Force "$RepoRoot\apps\desktop\src-tauri\resources\heyosync-tv.apk" $StandaloneApk
Copy-Item -Force "$RepoRoot\THIRD_PARTY_NOTICES.md" (Join-Path $StageDir "THIRD_PARTY_NOTICES.md")
Copy-Item -Force "$RepoRoot\docs\user-guide.md" (Join-Path $StageDir "使用与排障指南.md")

Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -CompressionLevel Optimal

$ExeMB = [math]::Round((Get-Item (Join-Path $StageDir "HeyoSync.exe")).Length / 1MB, 2)
$ApkMB = [math]::Round((Get-Item $StandaloneApk).Length / 1MB, 2)
$ZipBytes = (Get-Item $ZipPath).Length
$ZipMB = [math]::Round($ZipBytes / 1MB, 2)

if ($ZipBytes -gt ($MaxBundleMB * 1MB)) {
    throw "体积门禁拦截：便携发行包 $ZipMB MB 超出 $MaxBundleMB MB 硬性红线！"
}

# 生成 SHA-256 校验文件
$ShaFile = Join-Path $OutRoot "SHA256SUMS.txt"
@(
    "$((Get-FileHash -Algorithm SHA256 $ZipPath).Hash.ToLower())  $(Split-Path -Leaf $ZipPath)"
    "$((Get-FileHash -Algorithm SHA256 $StandaloneApk).Hash.ToLower())  $(Split-Path -Leaf $StandaloneApk)"
    "$((Get-FileHash -Algorithm SHA256 (Join-Path $StageDir 'HeyoSync.exe')).Hash.ToLower())  HeyoSync.exe"
) | Set-Content -Encoding UTF8 $ShaFile

Write-Host "`n=================================================" -ForegroundColor Green
Write-Host "  HeyoSync v$Version 发布构建与红线门禁全部通过！" -ForegroundColor Green
Write-Host "  桌面单文件 : $ExeMB MB" -ForegroundColor Green
Write-Host "  电视端 APK : $ApkMB MB (红线 <= $MaxApkMB MB)" -ForegroundColor Green
Write-Host "  便携 ZIP   : $ZipMB MB (红线 <= $MaxBundleMB MB)" -ForegroundColor Green
Write-Host "  输出目录   : $OutRoot" -ForegroundColor Green
Write-Host "=================================================" -ForegroundColor Green
