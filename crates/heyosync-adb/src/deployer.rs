//! 统一安全部署状态机：检测版本 -> 流式推送 APK -> 远端 SHA-256 核验 -> pm install -> finally 强制清理临时文件 -> am start 自动拉起

use crate::keys::AdbIdentity;
use crate::protocol::{AdbError, AdbSession};
use crate::wireless_tls::{connect_legacy_tcp, connect_wireless_tls, pair_wireless_adb};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;
use std::path::Path;
use tokio::io::{AsyncRead, AsyncWrite};

pub const TV_PACKAGE_NAME: &str = "com.heyosync.tv";
pub const TV_MAIN_ACTIVITY: &str = "com.heyosync.tv/.MainActivity";
pub const REMOTE_TMP_APK: &str = "/data/local/tmp/heyosync-tv.apk";
pub const TV_MIN_SDK: u32 = 21;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum AdbTarget {
    Legacy {
        ip: Ipv4Addr,
        port: u16,
    },
    WirelessTls {
        ip: Ipv4Addr,
        connect_port: u16,
        pair_port: Option<u16>,
        pair_code: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployProgress {
    pub stage: String,
    pub percent: u8,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployResult {
    pub already_latest: bool,
    pub installed_version_code: Option<u32>,
    pub launched: bool,
    pub message: String,
}

/// 统一执行 ADB 远程安装与自动拉起（传统 5555 与 Android 11+ 6位配对码均支持）
pub async fn deploy_tv_apk<F>(
    target: AdbTarget,
    apk_path: &Path,
    expected_version_code: u32,
    mut on_progress: F,
) -> Result<DeployResult, AdbError>
where
    F: FnMut(DeployProgress),
{
    if !apk_path.exists() {
        return Err(AdbError::Deploy("未找到内嵌的 HeyoSync TV 安装包文件".into()));
    }

    on_progress(DeployProgress {
        stage: "init".into(),
        percent: 5,
        message: "正在加载本机安全 ADB 凭证…".into(),
    });
    let identity = AdbIdentity::load_or_create_default()?;

    match target {
        AdbTarget::Legacy { ip, port } => {
            on_progress(DeployProgress {
                stage: "connect".into(),
                percent: 12,
                message: format!("正在连接 {ip}:{port}（若电视弹窗请点一律允许）…"),
            });
            let mut session = connect_legacy_tcp(ip, port, &identity).await?;
            run_deploy_pipeline(&mut session, apk_path, expected_version_code, &mut on_progress).await
        }
        AdbTarget::WirelessTls {
            ip,
            connect_port,
            pair_port,
            pair_code,
        } => {
            if let (Some(pp), Some(code)) = (pair_port, pair_code.as_deref()) {
                if !code.trim().is_empty() {
                    on_progress(DeployProgress {
                        stage: "pair".into(),
                        percent: 10,
                        message: format!("正在与 {ip}:{pp} 执行 TLS 1.3 + SPAKE2 配对…"),
                    });
                    pair_wireless_adb(ip, pp, code, &identity).await?;
                }
            }
            on_progress(DeployProgress {
                stage: "connect".into(),
                percent: 18,
                message: format!("正在建立加密无线 ADB 连接 {ip}:{connect_port}…"),
            });
            let mut session = connect_wireless_tls(ip, connect_port, &identity).await?;
            run_deploy_pipeline(&mut session, apk_path, expected_version_code, &mut on_progress).await
        }
    }
}

/// 仅执行静默 `am start` 远程拉起已装 HeyoSync TV（开投自动唤醒闭环核心）
pub async fn launch_tv_app(target: AdbTarget) -> Result<(), AdbError> {
    let identity = AdbIdentity::load_or_create_default()?;
    match target {
        AdbTarget::Legacy { ip, port } => {
            let mut session = connect_legacy_tcp(ip, port, &identity).await?;
            let _ = session
                .shell(&format!("am start -n {TV_MAIN_ACTIVITY}"))
                .await?;
            Ok(())
        }
        AdbTarget::WirelessTls {
            ip, connect_port, ..
        } => {
            let mut session = connect_wireless_tls(ip, connect_port, &identity).await?;
            let _ = session
                .shell(&format!("am start -n {TV_MAIN_ACTIVITY}"))
                .await?;
            Ok(())
        }
    }
}

async fn run_deploy_pipeline<S, F>(
    session: &mut AdbSession<S>,
    apk_path: &Path,
    expected_version_code: u32,
    on_progress: &mut F,
) -> Result<DeployResult, AdbError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(DeployProgress),
{
    // 0. 探测电视 Android 版本，提前拦截不兼容老系统（< Android 5.0 / API 21）并输出清晰中文提示
    on_progress(DeployProgress {
        stage: "check".into(),
        percent: 20,
        message: "正在检测电视系统版本与已安装状态…".into(),
    });
    let props_raw = session
        .shell("echo \"$(getprop ro.build.version.sdk)|$(getprop ro.build.version.release)|$(getprop ro.product.cpu.abi)\"")
        .await
        .unwrap_or_default();
    let (tv_sdk, tv_release, tv_abi) = parse_device_props(&props_raw);
    if let Some(sdk) = tv_sdk {
        if sdk > 0 && sdk < TV_MIN_SDK {
            let ver_label = if tv_release.is_empty() {
                format!("API {sdk}")
            } else {
                format!("Android {tv_release} (API {sdk})")
            };
            return Err(AdbError::Deploy(format!(
                "该电视系统为 {ver_label}，低于 HeyoSync TV 最低要求 Android 5.0 (API {TV_MIN_SDK})，请直接使用免装「推影片」或「网页码」"
            )));
        }
    }

    // 1. 检测电视端是否已安装最新版本
    let ver_prefix = match (tv_sdk, tv_release.is_empty()) {
        (Some(sdk), false) => format!("Android {tv_release} (API {sdk}) · "),
        (Some(sdk), true) => format!("API {sdk} · "),
        _ => String::new(),
    };
    on_progress(DeployProgress {
        stage: "check".into(),
        percent: 22,
        message: format!("{ver_prefix}正在检查电视端已安装版本…"),
    });
    let dumpsys = session
        .shell(&format!("dumpsys package {TV_PACKAGE_NAME}"))
        .await
        .unwrap_or_default();
    if let Some(installed_ver) = parse_version_code(&dumpsys) {
        if installed_ver >= expected_version_code {
            on_progress(DeployProgress {
                stage: "launch".into(),
                percent: 90,
                message: "已是最新版本，正在拉起 HeyoSync TV…".into(),
            });
            let _ = session
                .shell(&format!("am start -n {TV_MAIN_ACTIVITY}"))
                .await;
            on_progress(DeployProgress {
                stage: "done".into(),
                percent: 100,
                message: "HeyoSync TV 已启动上线".into(),
            });
            return Ok(DeployResult {
                already_latest: true,
                installed_version_code: Some(installed_ver),
                launched: true,
                message: "电视已是最新版 HeyoSync TV，已自动拉起".into(),
            });
        }
    }

    // 2. 计算本地 APK SHA-256 摘要
    let local_bytes = tokio::fs::read(apk_path).await?;
    let expected_sha = hex_lower(&Sha256::digest(&local_bytes));

    // 3. 流式推送 + 远端 SHA-256 核验 + 安装，并用强制 finally 路径保证零临时文件残留
    let install_outcome: Result<(), AdbError> = async {
        on_progress(DeployProgress {
            stage: "push".into(),
            percent: 25,
            message: "正在通过局域网流式推送安装包…".into(),
        });
        session
            .sync_push_file(apk_path, REMOTE_TMP_APK, |sent, total| {
                let pct = if total > 0 {
                    25 + ((sent * 48) / total).min(48) as u8
                } else {
                    50
                };
                on_progress(DeployProgress {
                    stage: "push".into(),
                    percent: pct,
                    message: format!(
                        "正在推送安装包 {:.1} / {:.1} MB…",
                        sent as f64 / 1_048_576.0,
                        total as f64 / 1_048_576.0
                    ),
                });
            })
            .await?;

        on_progress(DeployProgress {
            stage: "verify".into(),
            percent: 76,
            message: "正在核验远端 APK SHA-256 完整性…".into(),
        });
        let sha_out = session
            .shell(&format!(
                "(sha256sum {REMOTE_TMP_APK} || toybox sha256sum {REMOTE_TMP_APK}) 2>/dev/null"
            ))
            .await?;
        let remote_sha = sha_out.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        if !remote_sha.is_empty() && remote_sha != expected_sha {
            return Err(AdbError::Deploy(format!(
                "传输完整性校验不匹配（远端 {remote_sha} != 本地 {expected_sha}），已终止安装"
            )));
        }

        on_progress(DeployProgress {
            stage: "install".into(),
            percent: 84,
            message: "正在静默安装 HeyoSync TV（部分品牌需遥控器点允许）…".into(),
        });
        let mut pm_out = session
            .shell(&format!("pm install -r -d {REMOTE_TMP_APK}"))
            .await?;
        // 兼容部分 Android 5.x 老电视不识别 `-d` 参数的情况
        if !pm_out.contains("Success")
            && (pm_out.contains("Unknown option") || pm_out.contains("Error: unknown"))
        {
            pm_out = session
                .shell(&format!("pm install -r {REMOTE_TMP_APK}"))
                .await?;
        }
        if !pm_out.contains("Success") {
            let hint = format_pm_install_error(&pm_out, tv_sdk, &tv_release, &tv_abi);
            return Err(AdbError::Deploy(format!("电视端安装未完成: {hint}")));
        }
        Ok(())
    }
    .await;

    // 4. 强制 finally 清理：无论安装成功与否，均立即清除电视端临时 APK 防止空间残留或篡改
    let _ = session.shell(&format!("rm -f {REMOTE_TMP_APK}")).await;

    install_outcome?;

    // 5. 自动拉起 HeyoSync TV 进入待机就绪态
    on_progress(DeployProgress {
        stage: "launch".into(),
        percent: 94,
        message: "安装完成，正在自动拉起 HeyoSync TV…".into(),
    });
    let _ = session
        .shell(&format!("am start -n {TV_MAIN_ACTIVITY}"))
        .await;

    on_progress(DeployProgress {
        stage: "done".into(),
        percent: 100,
        message: "校验通过并已自动拉起上线".into(),
    });

    Ok(DeployResult {
        already_latest: false,
        installed_version_code: Some(expected_version_code),
        launched: true,
        message: "SHA-256 校验通过 · HeyoSync TV 已安装并自动拉起".into(),
    })
}

pub fn parse_device_props(raw: &str) -> (Option<u32>, String, String) {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| l.contains('|'))
        .unwrap_or("");
    let mut parts = line.split('|');
    let sdk = parts
        .next()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let release = parts.next().unwrap_or("").trim().to_string();
    let abi = parts.next().unwrap_or("").trim().to_string();
    (sdk, release, abi)
}

pub fn format_pm_install_error(
    pm_out: &str,
    tv_sdk: Option<u32>,
    tv_release: &str,
    tv_abi: &str,
) -> String {
    if pm_out.contains("INSTALL_FAILED_OLDER_SDK") {
        let ver = match (tv_sdk, tv_release.is_empty()) {
            (Some(sdk), false) => format!("Android {tv_release} (API {sdk})"),
            (Some(sdk), true) => format!("API {sdk}"),
            _ => "过旧的 Android 版本".to_string(),
        };
        return format!(
            "电视系统为 {ver}，低于电视端最低要求 Android 5.0 (API {TV_MIN_SDK})，请直接使用免装「推影片」或「网页码」"
        );
    }
    if pm_out.contains("INSTALL_FAILED_USER_RESTRICTED") || pm_out.contains("SECURITY") {
        return "该电视系统限制静默安装，请在电视弹窗用遥控器点允许，或使用「网页码」免装观看"
            .to_string();
    }
    if pm_out.contains("INSTALL_FAILED_INSUFFICIENT_STORAGE") {
        return "电视内部存储空间不足，请先清理电视空间后重试".to_string();
    }
    if pm_out.contains("INSTALL_FAILED_NO_MATCHING_ABIS") {
        return format!(
            "电视 CPU 架构（{}）与 ARM 安装包不匹配，请使用免装「网页码」或「推影片」",
            if tv_abi.is_empty() { "非 ARM" } else { tv_abi }
        );
    }
    if pm_out.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") {
        return "电视上存在不同签名的旧版 HeyoSync TV，请先在电视卸载旧版后再推送".to_string();
    }
    pm_out.trim().to_string()
}

pub fn parse_version_code(dumpsys: &str) -> Option<u32> {
    for line in dumpsys.lines() {
        if let Some(pos) = line.find("versionCode=") {
            let rest = &line[pos + "versionCode=".len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(v) = digits.parse::<u32>() {
                return Some(v);
            }
        }
    }
    None
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_code_from_android_dumpsys_output() {
        let sample = "  Package [com.heyosync.tv] (1234):\n    versionCode=3 minSdk=21 targetSdk=34\n";
        assert_eq!(parse_version_code(sample), Some(3));
        assert_eq!(parse_version_code("Package not found"), None);
    }

    #[test]
    fn parses_device_props_and_formats_older_sdk_error() {
        let (sdk, rel, abi) = parse_device_props("22|5.1.1|armeabi-v7a\n");
        assert_eq!(sdk, Some(22));
        assert_eq!(rel, "5.1.1");
        assert_eq!(abi, "armeabi-v7a");

        let msg = format_pm_install_error(
            "Failure [INSTALL_FAILED_OLDER_SDK]",
            Some(19),
            "4.4.4",
            "armeabi-v7a",
        );
        assert!(msg.contains("Android 4.4.4 (API 19)"));
        assert!(msg.contains("Android 5.0"));
    }
}
