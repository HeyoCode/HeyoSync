//! 投屏失败智能归因排查、滚动脱敏日志（2MB × 5）与诊断报告导出

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MB
const MAX_LOG_FILES: usize = 5;

static LOG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TroubleshootHint {
    pub code: String,
    pub title: String,
    pub cause: String,
    pub suggestions: Vec<String>,
    /// 前端可一键执行的快捷修复动作标识：fix_firewall | switch_nic | retry_scan | recover_audio | open_adb | fallback_web | reprepare_ports
    pub quick_action: Option<String>,
    pub quick_action_label: Option<String>,
}

/// 将底层技术异常归因为用户一眼能看懂的中文排障建议与一键修复入口
pub fn classify_cast_failure(raw_error: &str) -> TroubleshootHint {
    let lower = raw_error.to_ascii_lowercase();

    // 1. 优先识别 ADB 远程安装、无线配对与电视网络调试错误（避免其中包含的“端口”或“超时”被误判为本机端口冲突/防火墙）
    if lower.contains("adb")
        || lower.contains("网络调试")
        || lower.contains("无线调试")
        || lower.contains("无线配对")
        || lower.contains("配对码")
        || lower.contains("一律允许")
        || lower.contains("install_failed")
        || lower.contains("电视端安装未完成")
        || lower.contains("a_stls")
        || lower.contains("stls")
        || lower.contains(":5555")
    {
        return TroubleshootHint {
            code: "ADB_HANDSHAKE".into(),
            title: "电视 ADB 远程安装未开启、未授权或受固件限制".into(),
            cause: "电视未开启网络/无线调试、遥控器尚未点「一律允许」，或无线配对 6 位码弹窗已关闭作废。".into(),
            suggestions: vec![
                "点击「重新打开 ADB 安装」，对照当前电视品牌教程开启 ADB 调试与允许安装未知来源应用。".into(),
                "传统 5555 电视：观察电视屏幕是否弹出调试授权框，勾选「一律允许」并按确定后重试。".into(),
                "Android 11+ 电视：不要退出无线配对弹窗（退出后端口和 6 位码立即作废），并区分连接端口与配对端口。".into(),
            ],
            quick_action: Some("open_adb".into()),
            quick_action_label: Some("重新打开 ADB 安装".into()),
        };
    }

    // 2. 精确匹配本机服务端口绑定占用（不使用泛化的 `contains("端口")`，防止误伤远端端口连接错误）
    if lower.contains("addrinuse")
        || lower.contains("10048")
        || lower.contains("bind")
        || lower.contains("地址已在使用")
        || lower.contains("端口被占用")
        || lower.contains("端口占用")
    {
        return TroubleshootHint {
            code: "PORT_OCCUPIED".into(),
            title: "服务端口被本机其他程序占用".into(),
            cause: "局域网媒体或实时推流端口与其他软件发生冲突。".into(),
            suggestions: vec![
                "点击下方「重新预留空闲端口」，系统会自动避让到可用端口段。".into(),
                "查看下方端口体检列表，确认占用进程是否为旧实例或代理/下载工具。".into(),
            ],
            quick_action: Some("reprepare_ports".into()),
            quick_action_label: Some("重新预留空闲端口".into()),
        };
    }

    if lower.contains("防火墙")
        || lower.contains("timeout")
        || lower.contains("超时")
        || lower.contains("timed out")
        || lower.contains("refused")
        || lower.contains("10060")
        || lower.contains("10061")
    {
        return TroubleshootHint {
            code: "NETWORK_OR_FIREWALL".into(),
            title: "电视无法连通本机媒体流或连接超时".into(),
            cause: "常见原因：Windows 防火墙拦截入站、电脑与电视不在同一局域网网段，或电视休眠离线。".into(),
            suggestions: vec![
                "点击「一键放行防火墙」确保专用/域网络允许 HeyoSync 入站。".into(),
                "核对底栏本机 IP 与电视 IP 前三段一致（如均为 192.168.1.x），避免连到代理/WSL 虚拟网卡。".into(),
                "确认电视未处于深度待机或开启了路由器「AP 隔离 / 访客网络」。".into(),
            ],
            quick_action: Some("fix_firewall".into()),
            quick_action_label: Some("一键放行防火墙".into()),
        };
    }

    if lower.contains("未检测到可用的物理局域网网卡") || lower.contains("网卡") {
        return TroubleshootHint {
            code: "NO_PHYSICAL_NIC".into(),
            title: "未锁定有效的物理局域网网卡".into(),
            cause: "当前仅检测到虚拟网卡（WSL/VPN/Hyper-V）或网络连接已断开。".into(),
            suggestions: vec![
                "检查网线或 Wi-Fi 是否正常连接至家庭/办公路由器。".into(),
                "点击主界面左下角「本机 IP」手动指定连接路由器的物理网卡。".into(),
            ],
            quick_action: Some("switch_nic".into()),
            quick_action_label: Some("刷新局域网网卡".into()),
        };
    }

    if lower.contains("soap") || lower.contains("dlna") || lower.contains("avtransport") {
        return TroubleshootHint {
            code: "DLNA_REJECTED".into(),
            title: "电视自带 DLNA 服务拒播或不支持该格式".into(),
            cause: "部分电视原生 DLNA 播放器不支持 MKV 内封 DTS/AC3 音轨或无定长实时流。".into(),
            suggestions: vec![
                "实时投屏建议优先使用「网页码」免装通道（兼容所有电视浏览器，200~800ms）。".into(),
                "长期追剧与超低延迟投屏，强烈建议点击右上角闪电图标一键 ADB 安装 HeyoSync TV。".into(),
            ],
            quick_action: Some("open_adb".into()),
            quick_action_label: Some("一键 ADB 装端".into()),
        };
    }

    if lower.contains("编码器") || lower.contains("d3d11") || lower.contains("dxgi") || lower.contains("捕获") {
        return TroubleshootHint {
            code: "CAPTURE_OR_CODEC".into(),
            title: "画面捕获或硬件编码初始化受阻".into(),
            cause: "目标窗口已最小化/关闭、受版权保护（DRM），或显卡驱动重置导致采集上下文失效。".into(),
            suggestions: vec![
                "请先取消目标应用最小化，然后点击「刷新窗口」重新选择画面源。".into(),
                "如仅需投桌面演示，可优先选择「主显示器 1」整屏捕获。".into(),
            ],
            quick_action: Some("retry_scan".into()),
            quick_action_label: Some("重新体检环境".into()),
        };
    }

    if lower.contains("声音") || lower.contains("音频") || lower.contains("虚拟声卡") {
        return TroubleshootHint {
            code: "AUDIO_ROUTE".into(),
            title: "音频防回声路由异常".into(),
            cause: "当前电脑可能未插音箱/耳机，或系统音频服务发生重启。".into(),
            suggestions: vec![
                "点击「一键恢复电脑声音」立即还原默认播放设备并取消静音。".into(),
                "无音箱台式机若需「仅电视声」，可安装合法虚拟声卡后自动生效。".into(),
            ],
            quick_action: Some("recover_audio".into()),
            quick_action_label: Some("一键恢复电脑声音".into()),
        };
    }

    TroubleshootHint {
        code: "GENERAL_CAST_ERR".into(),
        title: "投屏未能顺利启动".into(),
        cause: redact_sensitive_text(raw_error),
        suggestions: vec![
            "先点击下方「重新体检」排查防火墙、端口占用和电视在线状态。".into(),
            "若问题持续，可导出脱敏诊断报告便于进一步定位。".into(),
        ],
        quick_action: Some("retry_scan".into()),
        quick_action_label: Some("重新体检环境".into()),
    }
}

/// 隐私脱敏：将 Windows 绝对文件路径与用户名替换为占位符，杜绝隐私视频文件名外泄
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // 匹配类似 C:\Users\xxx\... 或 F:\Movies\xxx.mkv
        if i + 2 < chars.len()
            && chars[i].is_ascii_alphabetic()
            && chars[i + 1] == ':'
            && (chars[i + 2] == '\\' || chars[i + 2] == '/')
        {
            out.push_str("<LOCAL_PATH>");
            i += 3;
            while i < chars.len()
                && !chars[i].is_whitespace()
                && !matches!(chars[i], '"' | '\'' | ')' | ']' | ',' | ';')
            {
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub fn default_log_dir() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("HeyoSync").join("logs")
}

/// 追加一条已脱敏日志（自动执行 2 MB × 5 文件轮转）
pub fn append_log_line(level: &str, category: &str, message: &str) {
    let _guard = LOG_LOCK.lock().ok();
    let dir = default_log_dir();
    let _ = fs::create_dir_all(&dir);
    let log_path = dir.join("heyosync.log");
    rotate_if_needed(&log_path);

    let safe_msg = redact_sensitive_text(message);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = writeln!(f, "[{ts}] [{level}] [{category}] {safe_msg}");
    }
}

fn rotate_if_needed(log_path: &Path) {
    let Ok(meta) = fs::metadata(log_path) else {
        return;
    };
    if meta.len() < MAX_LOG_BYTES {
        return;
    }
    for idx in (1..MAX_LOG_FILES).rev() {
        let from = log_path.with_extension(format!("log.{idx}"));
        let to = log_path.with_extension(format!("log.{}", idx + 1));
        if from.exists() {
            let _ = fs::rename(&from, &to);
        }
    }
    let _ = fs::rename(log_path, log_path.with_extension("log.1"));
}

/// 读取最近 N 行脱敏日志用于诊断报告导出
pub fn read_recent_logs(max_lines: usize) -> Vec<String> {
    let log_path = default_log_dir().join("heyosync.log");
    let Ok(content) = fs::read_to_string(log_path) else {
        return Vec::new();
    };
    let lines: Vec<String> = content.lines().map(str::to_string).collect();
    if lines.len() <= max_lines {
        lines
    } else {
        lines[lines.len() - max_lines..].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_local_file_paths_for_privacy() {
        let raw = r#"推送失败: 无法打开 F:\私人影片\秘密会议2026.mkv (C:\Users\Alice\Desktop\demo.mp4)"#;
        let clean = redact_sensitive_text(raw);
        assert!(!clean.contains("秘密会议2026"));
        assert!(!clean.contains("Alice"));
        assert!(clean.contains("<LOCAL_PATH>"));
    }

    #[test]
    fn classifies_common_cast_errors_into_actionable_hints() {
        let port = classify_cast_failure("os error 10048: AddrInUse bind failed");
        assert_eq!(port.code, "PORT_OCCUPIED");
        assert_eq!(port.quick_action.as_deref(), Some("reprepare_ports"));

        let fw = classify_cast_failure("推送至电视失败: connection timed out");
        assert_eq!(fw.code, "NETWORK_OR_FIREWALL");
        assert_eq!(fw.quick_action.as_deref(), Some("fix_firewall"));

        let adb = classify_cast_failure("ADB 安装未完成: INSTALL_FAILED_USER_RESTRICTED");
        assert_eq!(adb.code, "ADB_HANDSHAKE");
    }

    #[test]
    fn adb_and_wireless_pairing_errors_never_misclassify_as_port_occupied_or_firewall() {
        let pair_timeout =
            classify_cast_failure("Android 11+ 无线配对失败: 连接无线配对端口 192.168.1.50:37123 超时");
        assert_eq!(pair_timeout.code, "ADB_HANDSHAKE");
        assert_eq!(pair_timeout.quick_action.as_deref(), Some("open_adb"));

        let legacy_timeout =
            classify_cast_failure("ADB 协议错误: 连接 192.168.1.50:5555 超时，请确认电视已开启网络调试");
        assert_eq!(legacy_timeout.code, "ADB_HANDSHAKE");

        let tls_fail =
            classify_cast_failure("ADB 协议错误: A_STLS TLS 1.3 握手失败（请确认已完成 6 位码配对）");
        assert_eq!(tls_fail.code, "ADB_HANDSHAKE");
    }
}
