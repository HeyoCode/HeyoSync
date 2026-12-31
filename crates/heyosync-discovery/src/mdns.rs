//! mDNS 监听：发现 HeyoSync TV 接收端与 Android 11+ 无线 ADB 调试服务

use crate::brand_match::match_brand;
use heyosync_core::BrandSlug;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::net::Ipv4Addr;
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

/// 一次性短窗口扫描 mDNS 局域网服务（适合主动“扫描”触发；后续 Phase 3 同步保活常驻）
pub fn scan_mdns_blocking(timeout: Duration) -> Vec<MdnsDiscoveredService> {
    let Ok(daemon) = ServiceDaemon::new() else {
        return Vec::new();
    };

    let mut receivers = Vec::new();
    for svc in [SVC_HEYOSYNC_TV, SVC_ADB_TLS_PAIRING, SVC_ADB_TLS_CONNECT] {
        if let Ok(rx) = daemon.browse(svc) {
            receivers.push((svc.to_string(), rx));
        }
    }

    let deadline = std::time::Instant::now() + timeout;
    let mut results = Vec::new();

    while std::time::Instant::now() < deadline {
        for (svc_type, rx) in &receivers {
            while let Ok(ev) = rx.try_recv() {
                if let ServiceEvent::ServiceResolved(info) = ev {
                    let ip = info
                        .get_addresses_v4()
                        .into_iter()
                        .next()
                        .copied();
                    let Some(ip) = ip else { continue };
                    let props = info.get_properties();
                    let name = props.get_property_val_str("name").map(str::to_string).or_else(|| {
                        let raw = info.get_fullname().split('.').next().unwrap_or("");
                        if raw.is_empty() { None } else { Some(raw.to_string()) }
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
                        port: info.get_port(),
                        service_type: svc_type.clone(),
                        name,
                        version,
                        brand,
                    });
                }
            }
        }
        std::thread::sleep(Duration::from_millis(60));
    }

    let _ = daemon.shutdown();
    results
}
