//! 投屏失败一键全面体检引擎：物理网卡、防火墙、端口占用进程与避让、硬件编码、音频路由、目标电视连通性实测

use crate::firewall;
use heyosync_capture::list_playback_endpoints;
use heyosync_codec::{profile_for_preset, MfH264Encoder};
use heyosync_core::{
    append_log_line, default_log_dir, prepare_service_ports, read_recent_logs, PortPrepareReport,
    QualityPreset, TroubleshootHint, TvDevice,
};
use heyosync_discovery::{list_lan_interfaces, pick_lan_ip_for_target};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpStream;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticCheckItem {
    pub id: String,
    pub title: String,
    pub status: String, // "ok" | "warn" | "error"
    pub detail: String,
    pub action: Option<String>,
    pub action_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    pub checked_at: u64,
    pub host_lan_ip: Option<String>,
    pub port_report: PortPrepareReport,
    pub checks: Vec<DiagnosticCheckItem>,
    pub last_failure: Option<TroubleshootHint>,
}

pub async fn run_full_diagnostics(
    preferred_ip: Option<Ipv4Addr>,
    selected_device: Option<TvDevice>,
    last_failure: Option<TroubleshootHint>,
) -> DiagnosticReport {
    let checked_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let target_ip = selected_device.as_ref().map(|d| d.ip);
    let nics = list_lan_interfaces();
    let physical_cnt = nics.iter().filter(|n| !n.is_virtual).count();
    let virtual_cnt = nics.iter().filter(|n| n.is_virtual).count();
    let chosen_ip = pick_lan_ip_for_target(target_ip, preferred_ip);

    let mut checks = Vec::new();

    // 1. 物理局域网网卡体检
    checks.push(match chosen_ip {
        Some(ip) => DiagnosticCheckItem {
            id: "nic".into(),
            title: "物理局域网网卡".into(),
            status: "ok".into(),
            detail: format!("已锁定 {ip}（物理网卡 {physical_cnt} 个，已自动过滤虚拟网卡 {virtual_cnt} 个）"),
            action: None,
            action_label: None,
        },
        None => DiagnosticCheckItem {
            id: "nic".into(),
            title: "物理局域网网卡".into(),
            status: "error".into(),
            detail: format!("未检测到有效物理网卡（仅见虚拟网卡 {virtual_cnt} 个），请检查网线或 Wi-Fi"),
            action: Some("switch_nic".into()),
            action_label: Some("切换网卡".into()),
        },
    });

    // 2~6 项检查并发执行，将整体一键体检压缩至 1 秒内返回
    let bind_ip = chosen_ip.unwrap_or(Ipv4Addr::LOCALHOST);
    let tv_probe_dev = selected_device.clone();

    let fw_fut = tokio::task::spawn_blocking(firewall::check_firewall_status);
    let port_fut = tokio::task::spawn_blocking(move || prepare_service_ports(bind_ip));
    let codec_fut = tokio::task::spawn_blocking(|| {
        let mut p = profile_for_preset(QualityPreset::LowBandwidth);
        p.width = 640;
        p.height = 360;
        match MfH264Encoder::new(p) {
            Ok(enc) => (true, enc.is_hardware(), enc.encoder_name().to_string()),
            Err(e) => (false, false, e.to_string()),
        }
    });
    let audio_fut = tokio::task::spawn_blocking(list_playback_endpoints);
    let tv_fut = async move {
        let Some(dev) = tv_probe_dev else {
            return None;
        };
        let mut reachable = Vec::new();
        if probe_tcp(dev.ip, 19840).await {
            reachable.push("HeyoSync TV (19840)");
        }
        if let Some(p) = dev.adb_legacy_port {
            if probe_tcp(dev.ip, p).await {
                reachable.push("ADB (5555)");
            }
        }
        if let Some(ref url) = dev.dlna_av_transport {
            if let Some(port) = extract_port_from_url(url) {
                if probe_tcp(dev.ip, port).await {
                    reachable.push("DLNA");
                }
            }
        }
        Some((dev, reachable))
    };

    let (fw_res, port_res, codec_res, audio_res, tv_res) =
        tokio::join!(fw_fut, port_fut, codec_fut, audio_fut, tv_fut);

    // 2. 防火墙入站规则体检
    let fw = fw_res.unwrap_or_else(|_| firewall::FirewallStatus {
        allowed: false,
        rule_name: firewall::RULE_NAME.into(),
        exe_path: String::new(),
        message: "防火墙检测中断".into(),
    });
    checks.push(if fw.allowed {
        DiagnosticCheckItem {
            id: "firewall".into(),
            title: "Windows 防火墙入站".into(),
            status: "ok".into(),
            detail: "已放行 HeyoSync 专用/域网络入站连接".into(),
            action: None,
            action_label: None,
        }
    } else {
        DiagnosticCheckItem {
            id: "firewall".into(),
            title: "Windows 防火墙入站".into(),
            status: "warn".into(),
            detail: fw.message.clone(),
            action: Some("fix_firewall".into()),
            action_label: Some("一键放行".into()),
        }
    });

    // 3. 端口准备与占用冲突检测（含真实占用进程名与 PID + 自动避让端口）
    let port_report = port_res.unwrap_or_else(|_| PortPrepareReport {
        bind_ip: bind_ip.to_string(),
        all_ready: false,
        items: Vec::new(),
    });

    let occupied_list: Vec<String> = port_report
        .items
        .iter()
        .filter(|i| i.preferred_occupied)
        .map(|i| {
            let who = i
                .occupied_by
                .as_ref()
                .map(|o| format!("被 {} (PID {}) 占用", o.process_name, o.pid))
                .unwrap_or_else(|| "已被占用".to_string());
            format!(
                "{} 首选 {} {}，已自动避让至 {}",
                i.service, i.preferred_port, who, i.assigned_port
            )
        })
        .collect();

    checks.push(if !port_report.all_ready {
        DiagnosticCheckItem {
            id: "ports".into(),
            title: "局域网服务端口准备".into(),
            status: "error".into(),
            detail: "可用端口预留失败，请检查系统安全软件或重启网络适配器".into(),
            action: Some("reprepare_ports".into()),
            action_label: Some("重新预留".into()),
        }
    } else if !occupied_list.is_empty() {
        DiagnosticCheckItem {
            id: "ports".into(),
            title: "局域网服务端口准备".into(),
            status: "warn".into(),
            detail: occupied_list.join("；"),
            action: Some("reprepare_ports".into()),
            action_label: Some("复检端口".into()),
        }
    } else {
        let ports_str: Vec<String> = port_report
            .items
            .iter()
            .map(|i| i.assigned_port.to_string())
            .collect();
        DiagnosticCheckItem {
            id: "ports".into(),
            title: "局域网服务端口准备".into(),
            status: "ok".into(),
            detail: format!("首选端口 {} 全部空闲就绪（无冲突）", ports_str.join(" / ")),
            action: None,
            action_label: None,
        }
    });

    // 4. 硬件 H.264 视频编码器体检
    let codec_check = codec_res.unwrap_or((false, false, "编码器探测中断".into()));

    checks.push(if codec_check.0 && codec_check.1 {
        DiagnosticCheckItem {
            id: "codec".into(),
            title: "硬件低延迟编码器".into(),
            status: "ok".into(),
            detail: format!("已就绪：{}（硬件加速）", codec_check.2),
            action: None,
            action_label: None,
        }
    } else if codec_check.0 {
        DiagnosticCheckItem {
            id: "codec".into(),
            title: "硬件低延迟编码器".into(),
            status: "warn".into(),
            detail: format!("未命中独显硬编，已自动降级系统内置软编：{}", codec_check.2),
            action: None,
            action_label: None,
        }
    } else {
        DiagnosticCheckItem {
            id: "codec".into(),
            title: "硬件低延迟编码器".into(),
            status: "error".into(),
            detail: format!("编码器初始化受阻：{}", codec_check.2),
            action: None,
            action_label: None,
        }
    });

    // 5. 音频路由与合规虚拟声卡探测
    let endpoints = audio_res.unwrap_or_default();
    let has_phys = endpoints.iter().any(|e| !e.is_virtual);
    let has_virt = endpoints.iter().any(|e| e.is_virtual);
    checks.push(if has_phys {
        DiagnosticCheckItem {
            id: "audio".into(),
            title: "防回声音频路由".into(),
            status: "ok".into(),
            detail: if has_virt {
                "物理声卡免驱静音 + 合规虚拟声卡双层均就绪".into()
            } else {
                "检测到物理声卡，支持免驱进程回环静音防回声".into()
            },
            action: Some("recover_audio".into()),
            action_label: Some("恢复声音".into()),
        }
    } else if has_virt {
        DiagnosticCheckItem {
            id: "audio".into(),
            title: "防回声音频路由".into(),
            status: "ok".into(),
            detail: "无物理音箱，已自动探测到本机合法虚拟声卡端点可接管声音".into(),
            action: Some("recover_audio".into()),
            action_label: Some("恢复声音".into()),
        }
    } else {
        DiagnosticCheckItem {
            id: "audio".into(),
            title: "防回声音频路由".into(),
            status: "warn".into(),
            detail: "未检测到物理音箱与虚拟声卡（无音箱台式机可自行安装合法虚拟声卡以传声）".into(),
            action: None,
            action_label: None,
        }
    });

    // 6. 目标电视网络连通性实测
    if let Some((dev, reachable)) = tv_res {
        checks.push(if !reachable.is_empty() {
            DiagnosticCheckItem {
                id: "tv_link".into(),
                title: format!("目标电视连通性 ({})", dev.ip),
                status: "ok".into(),
                detail: format!("「{}」在线可达：{}", dev.name, reachable.join(" · ")),
                action: None,
                action_label: None,
            }
        } else {
            DiagnosticCheckItem {
                id: "tv_link".into(),
                title: format!("目标电视连通性 ({})", dev.ip),
                status: "error".into(),
                detail: format!(
                    "无法直连「{}」({}), 请检查电视是否开机、同网段或路由器 AP 隔离",
                    dev.name, dev.ip
                ),
                action: Some("retry_scan".into()),
                action_label: Some("重新扫描".into()),
            }
        });
    } else {
        checks.push(DiagnosticCheckItem {
            id: "tv_link".into(),
            title: "目标电视连通性".into(),
            status: "warn".into(),
            detail: "尚未选择局域网电视（可使用「网页码」免装直连，或点击顶部胶囊扫描/加 IP）".into(),
            action: Some("retry_scan".into()),
            action_label: Some("立即扫描".into()),
        });
    }

    append_log_line(
        "INFO",
        "diag",
        &format!(
            "完成一键体检: ip={:?}, fw={}, ports_ready={}",
            chosen_ip, fw.allowed, port_report.all_ready
        ),
    );

    DiagnosticReport {
        checked_at,
        host_lan_ip: chosen_ip.map(|i| i.to_string()),
        port_report,
        checks,
        last_failure,
    }
}

/// 导出已脱敏的诊断 JSON 报告至本地日志目录并返回路径
pub fn export_diagnostic_report(report: &DiagnosticReport) -> Result<String, String> {
    let dir = default_log_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建诊断目录失败: {e}"))?;
    let file_path = dir.join(format!("heyosync-diag-{}.json", report.checked_at));
    let bundle = serde_json::json!({
        "app": "HeyoSync",
        "version": env!("CARGO_PKG_VERSION"),
        "report": report,
        "recentRedactedLogs": read_recent_logs(200),
    });
    let pretty = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
    std::fs::write(&file_path, pretty).map_err(|e| format!("写入诊断报告失败: {e}"))?;
    Ok(file_path.to_string_lossy().into_owned())
}

async fn probe_tcp(ip: Ipv4Addr, port: u16) -> bool {
    tokio::time::timeout(
        Duration::from_millis(600),
        TcpStream::connect(SocketAddr::from((ip, port))),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

fn extract_port_from_url(url: &str) -> Option<u16> {
    let after_scheme = url.split("://").nth(1)?;
    let authority = after_scheme.split('/').next()?;
    let port_str = authority.split(':').nth(1)?;
    port_str.parse::<u16>().ok()
}
