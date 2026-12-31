//! 端口预准备、冲突自动避让与 Windows 占用进程定位诊断

use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};

/// HeyoSync 推荐优先端口区间（按服务隔离，避免固定单端口冲突，也便于企业网/路由器排障）
pub const DLNA_MEDIA_PORT_RANGE: std::ops::RangeInclusive<u16> = 19850..=19869;
pub const WEB_RECEIVER_PORT_RANGE: std::ops::RangeInclusive<u16> = 19870..=19889;
pub const DLNA_LIVE_TS_PORT_RANGE: std::ops::RangeInclusive<u16> = 19890..=19909;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortOwnerInfo {
    pub pid: u32,
    pub process_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortCheckItem {
    pub service: String,
    pub preferred_port: u16,
    pub assigned_port: u16,
    pub preferred_occupied: bool,
    pub occupied_by: Option<PortOwnerInfo>,
    pub ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortPrepareReport {
    pub bind_ip: String,
    pub all_ready: bool,
    pub items: Vec<PortCheckItem>,
}

/// 在给定优先端口区间内探测并返回一个立即可用的 TCP 端口；若整段都被占用则回退 0 由内核分配
pub fn pick_available_tcp_port(
    bind_ip: Ipv4Addr,
    range: std::ops::RangeInclusive<u16>,
) -> (u16, bool) {
    let preferred = *range.start();
    for port in range {
        if can_bind_tcp(bind_ip, port) {
            return (port, port != preferred);
        }
    }
    // 区间全部被占：回退 OS 临时端口确保永不因端口冲突阻断投屏
    if let Ok(listener) = TcpListener::bind(SocketAddr::from((bind_ip, 0))) {
        if let Ok(addr) = listener.local_addr() {
            return (addr.port(), true);
        }
    }
    (0, true)
}

/// 检查指定 IPv4 + 端口当前是否可被本机独占绑定
pub fn can_bind_tcp(bind_ip: Ipv4Addr, port: u16) -> bool {
    TcpListener::bind(SocketAddr::from((bind_ip, port))).is_ok()
}

/// 一键预检并准备 HeyoSync 全部投屏服务端口（若首选端口被占自动记录占用进程并给出避让端口）
pub fn prepare_service_ports(bind_ip: Ipv4Addr) -> PortPrepareReport {
    let specs: [(&str, std::ops::RangeInclusive<u16>); 3] = [
        ("本地原画媒体服务 (DLNA/TV)", DLNA_MEDIA_PORT_RANGE),
        ("网页极速免装接收端 (WebSocket)", WEB_RECEIVER_PORT_RANGE),
        ("DLNA 实时 MPEG-TS 兜底流", DLNA_LIVE_TS_PORT_RANGE),
    ];

    let mut items = Vec::with_capacity(specs.len());
    for (name, range) in specs {
        let preferred = *range.start();
        let (assigned, occupied) = pick_available_tcp_port(bind_ip, range);
        let owner = if occupied {
            inspect_tcp_port_owner(preferred)
        } else {
            None
        };
        items.push(PortCheckItem {
            service: name.to_string(),
            preferred_port: preferred,
            assigned_port: assigned,
            preferred_occupied: occupied,
            occupied_by: owner,
            ready: assigned > 0,
        });
    }

    let all_ready = items.iter().all(|i| i.ready);
    PortPrepareReport {
        bind_ip: bind_ip.to_string(),
        all_ready,
        items,
    }
}

/// 在 Windows 上轻量识别占用指定 TCP 监听端口的进程 PID 与名称（只读诊断，绝不强杀用户进程）
#[cfg(windows)]
pub fn inspect_tcp_port_owner(port: u16) -> Option<PortOwnerInfo> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let out = std::process::Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let suffix = format!(":{port}");
    let mut found_pid: Option<u32> = None;

    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 5 && cols[0].eq_ignore_ascii_case("TCP") && cols[1].ends_with(&suffix) {
            if let Ok(pid) = cols[4].parse::<u32>() {
                if pid > 0 {
                    found_pid = Some(pid);
                    break;
                }
            }
        }
    }

    let pid = found_pid?;
    let process_name = query_process_name_by_pid(pid).unwrap_or_else(|| format!("PID {pid}"));
    Some(PortOwnerInfo { pid, process_name })
}

#[cfg(windows)]
fn query_process_name_by_pid(pid: u32) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout);
    let first = line.lines().next()?.trim();
    if !first.starts_with('"') {
        return None;
    }
    first.split('"').nth(1).map(str::to_string)
}

#[cfg(not(windows))]
pub fn inspect_tcp_port_owner(_port: u16) -> Option<PortOwnerInfo> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatically_avoids_occupied_preferred_port() {
        // 故意先占用一个端口，验证自动避让到相邻空闲端口
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind occupied");
        let p = occupied.local_addr().unwrap().port();
        let range = p..=p.saturating_add(10);
        let (assigned, was_occupied) = pick_available_tcp_port(Ipv4Addr::LOCALHOST, range);
        assert!(was_occupied, "应检测到首选端口已被占用");
        assert_ne!(assigned, p, "应自动避让到其他空闲端口");
        assert!(assigned > 0);
        drop(occupied);
    }

    #[test]
    fn prepares_all_three_service_ports_cleanly() {
        let rep = prepare_service_ports(Ipv4Addr::LOCALHOST);
        assert!(rep.all_ready);
        assert_eq!(rep.items.len(), 3);
    }
}
