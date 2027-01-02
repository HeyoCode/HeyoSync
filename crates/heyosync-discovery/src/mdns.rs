//! mDNS 监听：仅在物理局域网网卡上发现 HeyoSync TV 接收端与 Android 11+ 无线 ADB 调试服务

use crate::brand_match::match_brand;
use crate::net_iface::{list_lan_interfaces, same_subnet, LocalInterface};
use heyosync_core::BrandSlug;
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

pub const SVC_HEYOSYNC_TV: &str = "_heyosync._tcp.local.";
pub const SVC_ADB_TLS_PAIRING: &str = "_adb-tls-pairing._tcp.local.";
pub const SVC_ADB_TLS_CONNECT: &str = "_adb-tls-connect._tcp.local.";

#[derive(Debug, Clone)]
pub struct MdnsDiscoveredService {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub service_type: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub brand: BrandSlug,
}

/// 从设备宣告的多个 IPv4 地址中优选非链路本地、且与本机物理网卡同子网的地址
fn pick_best_resolved_ipv4(addrs: &[Ipv4Addr], local_ifaces: &[LocalInterface]) -> Option<Ipv4Addr> {
    let valid: Vec<Ipv4Addr> = addrs
        .iter()
        .copied()
        .filter(|ip| {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_broadcast()
        })
        .collect();
    if valid.is_empty() {
        return None;
    }
    for candidate in &valid {
        if local_ifaces
            .iter()
            .any(|nic| !nic.is_virtual && same_subnet(nic.ip, *candidate, nic.netmask))
        {
            return Some(*candidate);
        }
    }
    valid.first().copied()
}

/// 一次性短窗口扫描 mDNS 局域网服务（严格限定在物理局域网网卡上避免虚拟网卡干扰）
pub fn scan_mdns_blocking(
    timeout: Duration,
    preferred_lan_ip: Option<Ipv4Addr>,
) -> Vec<MdnsDiscoveredService> {
    let Ok(daemon) = ServiceDaemon::new() else {
        return Vec::new();
    };

    let local_ifaces = list_lan_interfaces();
    let mut bind_ips: Vec<Ipv4Addr> = local_ifaces
        .iter()
        .filter(|i| !i.is_virtual)
        .map(|i| i.ip)
        .collect();
    if let Some(pref) = preferred_lan_ip {
        if local_ifaces.iter().any(|i| i.ip == pref) && !bind_ips.contains(&pref) {
            bind_ips.insert(0, pref);
        }
    }

    if !bind_ips.is_empty() {
        let _ = daemon.disable_interface(IfKind::All);
        for ip in &bind_ips {
            let _ = daemon.enable_interface(IfKind::Addr(IpAddr::V4(*ip)));
        }
    } else {
        let _ = daemon.disable_interface(IfKind::IPv6);
    }

    let mut receivers = Vec::new();
    for svc in [SVC_HEYOSYNC_TV, SVC_ADB_TLS_PAIRING, SVC_ADB_TLS_CONNECT] {
        if let Ok(rx) = daemon.browse(svc) {
            receivers.push((svc.to_string(), rx));
        }
    }

    let deadline = std::time::Instant::now() + timeout;
    let mut seen: HashSet<(Ipv4Addr, String, u16)> = HashSet::new();
    let mut results = Vec::new();

    while std::time::Instant::now() < deadline {
        for (svc_type, rx) in &receivers {
            while let Ok(ev) = rx.try_recv() {
                if let ServiceEvent::ServiceResolved(info) = ev {
                    let v4_list: Vec<Ipv4Addr> = info.get_addresses_v4().into_iter().copied().collect();
                    let Some(ip) = pick_best_resolved_ipv4(&v4_list, &local_ifaces) else {
                        continue;
                    };
                    let port = info.get_port();
                    if port == 0 || !seen.insert((ip, svc_type.clone(), port)) {
                        continue;
                    }
                    let props = info.get_properties();
                    let name = props.get_property_val_str("name").map(str::to_string).or_else(|| {
                        let raw = info.get_fullname().split('.').next().unwrap_or("");
                        if raw.is_empty() {
                            None
                        } else {
                            Some(raw.to_string())
                        }
                    });
                    let version = props.get_property_val_str("ver").map(str::to_string);
                    let brand = match_brand(
                        props
                            .get_property_val_str("brand")
                            .or(name.as_deref())
                            .unwrap_or(""),
                    );
                    results.push(MdnsDiscoveredService {
                        ip,
                        port,
                        service_type: svc_type.clone(),
                        name,
                        version,
                        brand,
                    });
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    if let Ok(status_rx) = daemon.shutdown() {
        let _ = status_rx.recv_timeout(Duration::from_millis(200));
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_same_subnet_non_link_local_ipv4_from_mdns_addrs() {
        let local = vec![LocalInterface {
            name: "以太网".into(),
            ip: Ipv4Addr::new(192, 168, 5, 19),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            is_virtual: false,
            is_wired_hint: true,
            score: 700,
        }];
        let candidates = vec![
            Ipv4Addr::new(169, 254, 12, 34),
            Ipv4Addr::new(10, 0, 2, 15),
            Ipv4Addr::new(192, 168, 5, 27),
        ];
        assert_eq!(
            pick_best_resolved_ipv4(&candidates, &local),
            Some(Ipv4Addr::new(192, 168, 5, 27))
        );
        assert_eq!(
            pick_best_resolved_ipv4(&[Ipv4Addr::new(169, 254, 1, 2), Ipv4Addr::LOCALHOST], &local),
            None
        );
    }
}
