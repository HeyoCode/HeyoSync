//! 应用元信息（作者 / GitHub 页面）与绿色便携版安全在线更新引擎
//!
//! 设计原则：
//! 1. 仅信任官方 GitHub Release API（HeyoCode/HeyoSync）与受控 HTTPS 下载链路；
//! 2. 支持默认直连、3 个精选国内加速镜像与用户自定义 HTTPS 镜像前缀；
//! 3. 无论走官方源还是镜像加速，下载后均强制执行 SHA-256 逐字节完整性校验，不匹配立即销毁并中止；
//! 4. 热替换前自动备份旧版可执行文件，失败自动回滚，并在退出前确保停止投屏与恢复系统音频。

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

pub const APP_NAME: &str = "HeyoSync";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const EMBEDDED_TV_VERSION: &str = "0.1.5";
pub const AUTHOR_NAME: &str = "Heyo";
pub const LICENSE_NAME: &str = "MIT License";
pub const GITHUB_REPO_URL: &str = "https://github.com/HeyoCode/HeyoSync";
pub const GITHUB_AUTHOR_URL: &str = "https://github.com/HeyoCode";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/HeyoCode/HeyoSync/releases";
pub const GITHUB_ISSUES_URL: &str = "https://github.com/HeyoCode/HeyoSync/issues";
const GITHUB_LATEST_API_URL: &str =
    "https://api.github.com/repos/HeyoCode/HeyoSync/releases/latest";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 精选 GitHub 加速镜像预设项
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorPreset {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub description: String,
}

/// 软件元信息与持久化更新偏好
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppMetaInfo {
    pub app_name: String,
    pub version: String,
    pub embedded_tv_version: String,
    pub embedded_tv_version_code: u32,
    pub author: String,
    pub license: String,
    pub github_repo_url: String,
    pub github_author_url: String,
    pub github_releases_url: String,
    pub github_issues_url: String,
    pub mirror_prefix: String,
    pub mirror_presets: Vec<MirrorPreset>,
}

/// 检查更新结果
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_name: String,
    pub release_notes: String,
    pub release_url: String,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
    pub download_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub sha256_sums_url: Option<String>,
    pub mirror_prefix: String,
}

/// 下载与安装进度事件
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressEvent {
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: u8,
    pub message: String,
}

/// 持久化更新偏好、界面语言与自动检查状态
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePersistedState {
    #[serde(default)]
    mirror_prefix: String,
    #[serde(default)]
    last_auto_check_ts: u64,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseApi {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    html_url: String,
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAssetApi>,
}

#[derive(Debug, Deserialize)]
struct GithubAssetApi {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

pub fn default_mirror_presets() -> Vec<MirrorPreset> {
    vec![
        MirrorPreset {
            id: "gh-proxy".into(),
            name: "GH-Proxy 全球".into(),
            prefix: "https://gh-proxy.com/".into(),
            description: "Cloudflare 边缘节点，通用稳定".into(),
        },
        MirrorPreset {
            id: "hk-gh-proxy".into(),
            name: "GH-Proxy 香港".into(),
            prefix: "https://hk.gh-proxy.com/".into(),
            description: "香港近源节点，国内延迟低".into(),
        },
        MirrorPreset {
            id: "ghproxy-net".into(),
            name: "GHProxy 备用".into(),
            prefix: "https://ghproxy.net/".into(),
            description: "备用公共开源加速节点".into(),
        },
    ]
}

fn data_root_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("HeyoSync")
}

fn state_file_path() -> PathBuf {
    data_root_dir().join("update_state.json")
}

fn load_persisted_state() -> UpdatePersistedState {
    let path = state_file_path();
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_persisted_state(state: &UpdatePersistedState) -> Result<(), String> {
    let dir = data_root_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新配置目录失败: {e}"))?;
    let json = serde_json::to_string_pretty(state).map_err(|e| format!("序列化更新配置失败: {e}"))?;
    fs::write(state_file_path(), json).map_err(|e| format!("写入更新配置失败: {e}"))?;
    Ok(())
}

/// 规范化并校验镜像前缀：空串表示直连官方源；非空时必须为合法 https:// 公网域名（禁止内网 SSRF、userinfo 与 query 注入）
pub fn normalize_mirror_prefix(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("镜像加速前缀不能包含空格或换行符".into());
    }
    if !trimmed.starts_with("https://") {
        return Err("镜像加速前缀必须以 https:// 开头（例如 https://gh-proxy.com/）".into());
    }
    if trimmed.contains('@') || trimmed.contains('?') || trimmed.contains('#') || trimmed.contains('\\') {
        return Err("镜像加速前缀不允许包含认证信息、查询参数或反斜杠".into());
    }
    let after_scheme = &trimmed["https://".len()..];
    let authority = after_scheme.split('/').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.starts_with('[')
    {
        return Err("镜像加速前缀必须使用有效的公网域名（不支持 localhost 或裸 IP）".into());
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Err("出于安全考虑，镜像加速前缀不支持直接使用 IP 地址".into());
    }
    let clean = trimmed.trim_end_matches('/');
    Ok(format!("{clean}/"))
}

/// 获取应用作者、GitHub 链接与当前更新镜像配置
pub fn get_app_meta(embedded_tv_version_code: u32) -> AppMetaInfo {
    let persisted = load_persisted_state();
    AppMetaInfo {
        app_name: APP_NAME.into(),
        version: APP_VERSION.into(),
        embedded_tv_version: EMBEDDED_TV_VERSION.into(),
        embedded_tv_version_code,
        author: AUTHOR_NAME.into(),
        license: LICENSE_NAME.into(),
        github_repo_url: GITHUB_REPO_URL.into(),
        github_author_url: GITHUB_AUTHOR_URL.into(),
        github_releases_url: GITHUB_RELEASES_URL.into(),
        github_issues_url: GITHUB_ISSUES_URL.into(),
        mirror_prefix: persisted.mirror_prefix,
        mirror_presets: default_mirror_presets(),
    }
}

/// 保存用户选择或自定义的 GitHub 镜像加速前缀
pub fn set_update_mirror(prefix: &str) -> Result<String, String> {
    let normalized = normalize_mirror_prefix(prefix)?;
    let mut persisted = load_persisted_state();
    persisted.mirror_prefix = normalized.clone();
    save_persisted_state(&persisted)?;
    Ok(normalized)
}

/// 规范化语言代码（目前支持 zh-CN 与 en）
pub fn normalize_language(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "en" || lower.starts_with("en-") || lower.starts_with("en_") {
        "en"
    } else {
        "zh-CN"
    }
}

/// 读取已持久化的界面语言（未设置时返回 None，由前端按系统语言自动判定）
pub fn get_saved_language() -> Option<String> {
    load_persisted_state()
        .language
        .map(|l| normalize_language(&l).to_string())
}

/// 持久化界面语言偏好
pub fn save_language(lang: &str) -> Result<String, String> {
    let normalized = normalize_language(lang).to_string();
    let mut persisted = load_persisted_state();
    persisted.language = Some(normalized.clone());
    save_persisted_state(&persisted)?;
    Ok(normalized)
}

/// 安全打开外部 GitHub 链接（严格限定 HeyoCode 白名单，杜绝命令注入）
pub fn open_external_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !is_allowed_external_url(trimmed) {
        return Err("仅允许打开 HeyoSync 官方 GitHub 相关页面链接".into());
    }
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("无法拉起默认浏览器: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("当前仅支持在 Windows 桌面环境打开外部链接".into())
    }
}

pub fn is_allowed_external_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_whitespace() || c.is_control())
        || url.contains("..")
        || url.contains('\\')
        || url.contains('"')
    {
        return false;
    }
    url == GITHUB_AUTHOR_URL
        || url == GITHUB_REPO_URL
        || url.starts_with("https://github.com/HeyoCode/HeyoSync/")
}

/// 解析语义化版本号 (major, minor, patch, pre_release)
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match clean.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (clean, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, pre))
}

/// 判断 candidate 是否严格新于 current
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    match (cur.0, cur.1, cur.2).cmp(&(cand.0, cand.1, cand.2)) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => match (&cur.3, &cand.3) {
            // 正式版 > 同版本号预发布版
            (Some(_), None) => true,
            (Some(a), Some(b)) => b > a,
            _ => false,
        },
    }
}

/// 校验官方 Release 下载 URL 是否属于本仓库域名白名单
pub fn is_official_release_download_url(url: &str) -> bool {
    url.starts_with("https://github.com/HeyoCode/HeyoSync/releases/download/")
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://release-assets.githubusercontent.com/")
}

/// 根据镜像前缀构造最终下载地址
pub fn build_effective_download_url(
    official_url: &str,
    mirror_prefix: &str,
) -> Result<String, String> {
    if !is_official_release_download_url(official_url) {
        return Err("更新包地址不在官方 GitHub Release 白名单内，已拒绝下载".into());
    }
    let normalized = normalize_mirror_prefix(mirror_prefix)?;
    if normalized.is_empty() {
        Ok(official_url.to_string())
    } else {
        Ok(format!("{normalized}{official_url}"))
    }
}

/// 从 SHA256SUMS.txt 文本中提取指定文件名的 64 位小写 SHA-256
pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name.eq_ignore_ascii_case(asset_name)
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn build_http_client(
    connect_secs: u64,
    timeout_secs: u64,
    use_system_proxy: bool,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("HeyoSync/{APP_VERSION} (Windows; +https://github.com/HeyoCode/HeyoSync)"))
        .connect_timeout(Duration::from_secs(connect_secs))
        .timeout(Duration::from_secs(timeout_secs));
    if !use_system_proxy {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

fn is_english_pref() -> bool {
    get_saved_language().is_some_and(|l| l.eq_ignore_ascii_case("en"))
}

/// 优先遵循 Windows 系统代理（如 Clash/V2Ray），若代理连接失败则以短超时自动回退直连重试一次，并记录脱敏日志
async fn send_get_with_proxy_fallback(
    url: &str,
    timeout_secs: u64,
    accept_github_json: bool,
) -> Result<reqwest::Response, String> {
    let make_req = |client: &reqwest::Client| {
        let mut req = client.get(url);
        if accept_github_json {
            req = req.header("Accept", "application/vnd.github+json");
        }
        req
    };

    let primary = build_http_client(8, timeout_secs, true)?;
    match make_req(&primary).send().await {
        Ok(resp) => Ok(resp),
        Err(first_err) => {
            heyosync_core::append_log_line(
                "WARN",
                "updater",
                &format!("system-proxy request failed, retrying direct: {first_err}"),
            );
            let fallback_timeout = if timeout_secs > 30 { timeout_secs } else { 8 };
            let direct = build_http_client(5, fallback_timeout, false)?;
            make_req(&direct).send().await.map_err(|direct_err| {
                heyosync_core::append_log_line(
                    "WARN",
                    "updater",
                    &format!("direct fallback also failed: {direct_err}"),
                );
                let is_en = is_english_pref();
                if first_err.is_timeout() || direct_err.is_timeout() {
                    if is_en {
                        "Timed out connecting to GitHub. Check your network/proxy, try a mirror, or open Releases manually.".to_string()
                    } else {
                        "连接 GitHub 超时，请检查网络或代理设置，也可尝试下方加速镜像或手动下载".to_string()
                    }
                } else if is_en {
                    "Failed to connect to GitHub. Check your network/proxy or open Releases manually.".to_string()
                } else {
                    "连接 GitHub 失败，请检查网络/代理连接，或点击下方手动打开 Releases 页面".to_string()
                }
            })
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 检查最新 GitHub Release（启动自动检查时记录检查时间，确保每次冷启动都能及时发现新版本）
pub async fn check_for_updates(auto_mode: bool) -> Result<Option<UpdateCheckResult>, String> {
    let mut persisted = load_persisted_state();
    let now = now_unix_secs();

    let resp = send_get_with_proxy_fallback(GITHUB_LATEST_API_URL, 12, true).await?;

    if !resp.status().is_success() {
        return Err(format!(
            "GitHub API 返回异常状态 {}，请稍后再试或手动打开 Releases 页面",
            resp.status()
        ));
    }

    let release: GithubReleaseApi = resp
        .json()
        .await
        .map_err(|e| format!("解析 GitHub Release 元数据失败: {e}"))?;

    if auto_mode {
        persisted.last_auto_check_ts = now;
        let _ = save_persisted_state(&persisted);
    }

    let latest_version = release.tag_name.trim_start_matches(['v', 'V']).to_string();
    let has_update = is_newer_version(APP_VERSION, &latest_version);

    let zip_asset = release.assets.iter().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        lower.ends_with("-win-x64-portable.zip") || lower.ends_with("portable.zip")
    });
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"));

    let expected_sha256 = zip_asset.and_then(|a| {
        a.digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
            .map(|h| h.to_ascii_lowercase())
    });

    Ok(Some(UpdateCheckResult {
        current_version: APP_VERSION.into(),
        latest_version,
        has_update,
        release_name: release.name.unwrap_or_else(|| release.tag_name.clone()),
        release_notes: release.body.unwrap_or_default(),
        release_url: release.html_url,
        published_at: release.published_at,
        asset_name: zip_asset.map(|a| a.name.clone()),
        asset_size: zip_asset.map(|a| a.size),
        download_url: zip_asset.map(|a| a.browser_download_url.clone()),
        expected_sha256,
        sha256_sums_url: sums_asset.map(|a| a.browser_download_url.clone()),
        mirror_prefix: persisted.mirror_prefix,
    }))
}

fn emit_progress(
    app: &AppHandle,
    stage: &str,
    downloaded_bytes: u64,
    total_bytes: u64,
    message: impl Into<String>,
) {
    let percent = if total_bytes > 0 {
        ((downloaded_bytes.saturating_mul(100)) / total_bytes).min(100) as u8
    } else {
        0
    };
    let _ = app.emit(
        "heyosync://update-progress",
        UpdateProgressEvent {
            stage: stage.into(),
            downloaded_bytes,
            total_bytes,
            percent,
            message: message.into(),
        },
    );
}

/// 预检当前程序所在目录是否可写（防止放在 Program Files 等只读目录时半途失败）
fn verify_install_dir_writable(install_dir: &Path) -> Result<(), String> {
    let probe = install_dir.join(format!(".heyosync-write-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(format!(
            "当前程序目录「{}」无写入权限（{e}），请点击「浏览器手动下载」覆盖更新，或将便携包移至非系统保护目录",
            install_dir.display()
        )),
    }
}

/// 安全解压便携包至 staging 目录（拦截 Zip Slip 路径穿越 + 128 MB 总解压上限防 Zip Bomb）
fn extract_portable_zip_safely(zip_path: &Path, staging_dir: &Path) -> Result<(), String> {
    const MAX_TOTAL_UNZIP_BYTES: u64 = 128 * 1024 * 1024;
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(staging_dir);
    }
    fs::create_dir_all(staging_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;

    let file = File::open(zip_path).map_err(|e| format!("打开更新压缩包失败: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("更新包不是有效的 ZIP 格式: {e}"))?;

    let mut total_written: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包条目失败: {e}"))?;
        let Some(enclosed) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            return Err("检测到非法压缩包路径，已中止更新".into());
        };
        if enclosed
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return Err("检测到路径穿越风险，已中止更新".into());
        }

        let out_path = staging_dir.join(&enclosed);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| format!("创建解压子目录失败: {e}"))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建解压父目录失败: {e}"))?;
            }
            let mut outfile =
                File::create(&out_path).map_err(|e| format!("写入解压文件失败: {e}"))?;
            let remaining = MAX_TOTAL_UNZIP_BYTES.saturating_sub(total_written);
            let mut limited = std::io::Read::take(&mut entry, remaining + 1);
            let written = std::io::copy(&mut limited, &mut outfile)
                .map_err(|e| format!("解压更新文件内容失败: {e}"))?;
            total_written = total_written.saturating_add(written);
            if total_written > MAX_TOTAL_UNZIP_BYTES {
                drop(outfile);
                let _ = fs::remove_dir_all(staging_dir);
                return Err("更新包解压体积超出安全上限（128 MB），已中止更新".into());
            }
        }
    }

    let new_exe = staging_dir.join("HeyoSync.exe");
    let meta = fs::metadata(&new_exe)
        .map_err(|_| "更新包内缺少 HeyoSync.exe，已取消替换".to_string())?;
    if meta.len() < 100 * 1024 {
        return Err("更新包内 HeyoSync.exe 体积异常，已取消替换".into());
    }
    Ok(())
}

/// 下载最新便携包 -> 强制 SHA-256 校验 -> 解压 -> 启动无窗热替换重启脚本
pub async fn download_and_prepare_update(
    app: &AppHandle,
    info: UpdateCheckResult,
    mirror_override: Option<String>,
) -> Result<(), String> {
    let official_url = info
        .download_url
        .as_deref()
        .ok_or_else(|| "当前 Release 未找到 Windows 绿色便携包，请手动前往 Releases 下载".to_string())?;
    let asset_name = info
        .asset_name
        .as_deref()
        .unwrap_or("HeyoSync-win-x64-portable.zip");

    let current_exe = std::env::current_exe().map_err(|e| format!("无法定位当前程序路径: {e}"))?;
    let install_dir = current_exe
        .parent()
        .ok_or_else(|| "无法解析当前程序所在目录".to_string())?
        .to_path_buf();
    verify_install_dir_writable(&install_dir)?;

    let mirror_prefix = match mirror_override {
        Some(m) => normalize_mirror_prefix(&m)?,
        None => load_persisted_state().mirror_prefix,
    };
    let effective_url = build_effective_download_url(official_url, &mirror_prefix)?;

    let update_dir = data_root_dir().join("updates");
    fs::create_dir_all(&update_dir).map_err(|e| format!("创建更新缓存目录失败: {e}"))?;
    // 使用固定安全缓存文件名，彻底杜绝外部版本号字符串引发的路径穿越
    let zip_path = update_dir.join("update-package.zip");
    let staging_dir = update_dir.join("staging");

    emit_progress(
        app,
        "downloading",
        0,
        info.asset_size.unwrap_or(0),
        if mirror_prefix.is_empty() {
            "正在直连 GitHub 下载更新包…".to_string()
        } else {
            format!("正在通过加速镜像下载更新包（{mirror_prefix}）…")
        },
    );

    // 安全红线：SHA256SUMS.txt 作为校验信任锚，严禁走第三方镜像站，必须直连官方 GitHub 源！
    let expected_hash = match info.expected_sha256 {
        Some(h) => h,
        None => {
            let sums_url = info.sha256_sums_url.as_deref().ok_or_else(|| {
                "当前 Release 缺少 SHA-256 校验信息，为保障安全已中止自动更新".to_string()
            })?;
            if !is_official_release_download_url(sums_url) {
                return Err("SHA256SUMS.txt 地址不在官方 GitHub 白名单内，已中止自动更新".into());
            }
            let sums_resp = send_get_with_proxy_fallback(sums_url, 20, false)
                .await
                .map_err(|e| format!("获取官方 SHA256SUMS.txt 失败（为防篡改不走镜像）：{e}"))?;
            if !sums_resp.status().is_success() {
                return Err(format!("获取官方 SHA256SUMS.txt 返回 {}", sums_resp.status()));
            }
            let sums_text = sums_resp
                .text()
                .await
                .map_err(|e| format!("读取 SHA256SUMS.txt 失败: {e}"))?;
            parse_sha256_for_asset(&sums_text, asset_name)
                .ok_or_else(|| "SHA256SUMS.txt 中未找到便携包校验值，已中止自动更新".to_string())?
        }
    };

    let resp = send_get_with_proxy_fallback(&effective_url, 180, false)
        .await
        .map_err(|e| format!("下载更新包失败（可尝试切换加速镜像或手动下载）：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "下载服务器返回异常状态 {}（可切换其他加速镜像或直连重试）",
            resp.status()
        ));
    }

    let total_bytes = resp.content_length().or(info.asset_size).unwrap_or(0);
    let mut out_file = File::create(&zip_path).map_err(|e| format!("创建更新临时文件失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    let mut stream = resp.bytes_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                drop(out_file);
                let _ = fs::remove_file(&zip_path);
                return Err(format!("下载中断: {e}"));
            }
        };
        if let Err(e) = out_file.write_all(&chunk) {
            drop(out_file);
            let _ = fs::remove_file(&zip_path);
            return Err(format!("写入更新缓存失败: {e}"));
        }
        hasher.update(&chunk);
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if last_emit.elapsed() >= Duration::from_millis(120) {
            emit_progress(
                app,
                "downloading",
                downloaded,
                total_bytes,
                format!(
                    "正在下载 {:.2} MB / {:.2} MB",
                    downloaded as f64 / 1_048_576.0,
                    total_bytes.max(downloaded) as f64 / 1_048_576.0
                ),
            );
            last_emit = std::time::Instant::now();
        }
    }
    out_file.flush().map_err(|e| format!("刷新更新文件失败: {e}"))?;
    drop(out_file);

    emit_progress(app, "verifying", downloaded, total_bytes.max(downloaded), "正在校验 SHA-256 完整性…");
    let actual_hash = format!("{:x}", hasher.finalize());
    if !actual_hash.eq_ignore_ascii_case(&expected_hash) {
        let _ = fs::remove_file(&zip_path);
        return Err(format!(
            "安全拦截：更新包 SHA-256 校验不匹配（可能被劫持或下载损坏），已自动删除临时文件！\n期望: {}\n实际: {}",
            &expected_hash[..16],
            &actual_hash[..16]
        ));
    }

    emit_progress(app, "extracting", downloaded, total_bytes.max(downloaded), "校验通过，正在解压新版本…");
    let zip_clone = zip_path.clone();
    let staging_clone = staging_dir.clone();
    tokio::task::spawn_blocking(move || extract_portable_zip_safely(&zip_clone, &staging_clone))
        .await
        .map_err(|e| format!("解压任务异常: {e}"))??;

    emit_progress(
        app,
        "restarting",
        downloaded,
        total_bytes.max(downloaded),
        "准备完成，正在安全替换并重启 HeyoSync…",
    );

    spawn_replace_and_restart_script(&install_dir, &current_exe, &staging_dir, &zip_path)?;
    Ok(())
}

/// 生成并脱离拉起无窗 PowerShell 热替换脚本：等待旧 PID 退出 -> 备份/替换 -> 重启新版
fn spawn_replace_and_restart_script(
    install_dir: &Path,
    current_exe: &Path,
    staging_dir: &Path,
    zip_path: &Path,
) -> Result<(), String> {
    let script_path = data_root_dir().join("updates").join("apply-update.ps1");
    let old_pid = std::process::id();
    let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");

    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$OldPid = {old_pid}
$InstallDir = '{install_dir}'
$CurrentExe = '{current_exe}'
$StagingDir = '{staging_dir}'
$ZipPath = '{zip_path}'
$BackupExe = "$CurrentExe.bak"

$Exited = $false
for ($i = 0; $i -lt 66; $i++) {{
    if (-not (Get-Process -Id $OldPid -ErrorAction SilentlyContinue)) {{
        $Exited = $true
        break
    }}
    Start-Sleep -Milliseconds 300
}}
if (-not $Exited) {{
    throw "旧版 HeyoSync (PID $OldPid) 未在预期时间内退出，已取消覆盖"
}}

try {{
    if (Test-Path -LiteralPath $BackupExe) {{ Remove-Item -LiteralPath $BackupExe -Force -ErrorAction SilentlyContinue }}
    if (Test-Path -LiteralPath $CurrentExe) {{ Move-Item -LiteralPath $CurrentExe -Destination $BackupExe -Force }}
    Get-ChildItem -LiteralPath $StagingDir | Copy-Item -Destination $InstallDir -Recurse -Force
    Remove-Item -LiteralPath $BackupExe -Force -ErrorAction SilentlyContinue
}} catch {{
    if ((Test-Path -LiteralPath $BackupExe) -and (-not (Test-Path -LiteralPath $CurrentExe))) {{
        Move-Item -LiteralPath $BackupExe -Destination $CurrentExe -Force -ErrorAction SilentlyContinue
    }}
    throw
}}

$LaunchExe = Join-Path $InstallDir 'HeyoSync.exe'
if (-not (Test-Path -LiteralPath $LaunchExe)) {{ $LaunchExe = $CurrentExe }}
Start-Process -FilePath $LaunchExe -WorkingDirectory $InstallDir
Remove-Item -LiteralPath $StagingDir -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $ZipPath -Force -ErrorAction SilentlyContinue
"#,
        old_pid = old_pid,
        install_dir = esc(install_dir),
        current_exe = esc(current_exe),
        staging_dir = esc(staging_dir),
        zip_path = esc(zip_path),
    );

    // 显式写入 UTF-8 BOM，确保中文 Windows 下 PowerShell 5.1 正确解析中文路径
    let mut bom_bytes = Vec::with_capacity(3 + script.len());
    bom_bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bom_bytes.extend_from_slice(script.as_bytes());
    fs::write(&script_path, &bom_bytes)
        .map_err(|e| format!("写入更新替换脚本失败: {e}"))?;

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &script_path.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("拉起更新替换脚本失败: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("自动热替换仅支持 Windows 平台".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.0-beta.1", "0.1.0"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0-rc.1"));
    }

    #[test]
    fn validates_mirror_prefix_and_download_whitelist() {
        assert_eq!(normalize_mirror_prefix("  ").unwrap(), "");
        assert_eq!(
            normalize_mirror_prefix("https://gh-proxy.com").unwrap(),
            "https://gh-proxy.com/"
        );
        assert!(normalize_mirror_prefix("http://gh-proxy.com/").is_err());
        assert!(normalize_mirror_prefix("https://evil.com/ a").is_err());
        assert!(normalize_mirror_prefix("https://127.0.0.1/").is_err());
        assert!(normalize_mirror_prefix("https://192.168.1.1/").is_err());
        assert!(normalize_mirror_prefix("https://gh-proxy.com@evil.com/").is_err());
        assert!(normalize_mirror_prefix("https://evil.com/?u=").is_err());

        let official =
            "https://github.com/HeyoCode/HeyoSync/releases/download/v0.1.0/HeyoSync-v0.1.0-win-x64-portable.zip";
        assert_eq!(
            build_effective_download_url(official, "https://hk.gh-proxy.com").unwrap(),
            format!("https://hk.gh-proxy.com/{official}")
        );
        assert!(build_effective_download_url("https://evil.example/a.zip", "").is_err());
    }

    #[test]
    fn parses_sha256_sums_and_external_url_whitelist() {
        let sums = "a954c684b3a9a5d59de30e3927e4526488780539b6ec0c868403a554817f04c9  HeyoSync-v0.1.0-win-x64-portable.zip\n";
        assert_eq!(
            parse_sha256_for_asset(sums, "HeyoSync-v0.1.0-win-x64-portable.zip").as_deref(),
            Some("a954c684b3a9a5d59de30e3927e4526488780539b6ec0c868403a554817f04c9")
        );
        assert!(is_allowed_external_url("https://github.com/HeyoCode/HeyoSync"));
        assert!(is_allowed_external_url("https://github.com/HeyoCode/HeyoSync/releases"));
        assert!(is_allowed_external_url("https://github.com/HeyoCode"));
        assert!(!is_allowed_external_url("https://github.com/HeyoCode/HeyoSyncEvil"));
        assert!(!is_allowed_external_url("https://github.com/HeyoCode/HeyoSync.evil.com/phish"));
        assert!(!is_allowed_external_url("https://evil.com/phishing"));
        assert!(!is_allowed_external_url("https://github.com/HeyoCode/HeyoSync & calc.exe"));
    }
}
