//! 统一设备注册表：按 IPv4 去重融合 SSDP / mDNS / ADB 5555 / 手动添加设备并持久化

use crate::mdns::{scan_mdns_blocking, MdnsDiscoveredService, SVC_ADB_TLS_CONNECT, SVC_ADB_TLS_PAIRING, SVC_HEYOSYNC_TV};
use crate::ssdp::{scan_ssdp_devices, DlnaDiscoveredDevice};
use heyosync_core::{BrandSlug, TvDevice};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Default)]
pub struct DeviceRegistry {
    by_ip: BTreeMap<Ipv4Addr, TvDevice>,
    storage_path: Option<PathBuf>,
}

impl DeviceRegistry {
    pub fn new_default_storage() -> Self {
        let storage_path = dirs::data_local_dir().map(|d| d.join("HeyoSync").join("devices.json"));
        let mut reg = Self {
            by_ip: BTreeMap::new(),
            storage_path,
        };
        reg.load_persisted();
        reg
    }

    /// 供单元测试使用的纯内存实例
    pub fn new_in_memory() -> Self {
        Self::default()
    }

    fn load_persisted(&mut self) {
        let Some(path) = &self.storage_path else { return };
        let Ok(raw) = std::fs::read_to_string(path) else { return };
        if let Ok(saved) = serde_json::from_str::<Vec<TvDevice>>(&raw) {
            for mut dev in saved {
                // 启动时先重置在线标志，待本次扫描确认
                dev.app_online = false;
                self.by_ip.insert(dev.ip, dev);
            }
        }
    }

    pub fn save_persisted(&self) {
        let Some(path) = &self.storage_path else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let pinned_or_known: Vec<&TvDevice> = self
            .by_ip
            .values()
            .filter(|d| d.pinned || d.adb_authorized)
            .collect();
        if let Ok(json) = serde_json::to_string_pretty(&pinned_or_known) {
            let _ = std::fs::write(path, json);
        }
    }

    /// 融合一条 SSDP 发现的 DLNA 电视能力
    pub fn merge_dlna(&mut self, dlna: DlnaDiscoveredDevice) {
        let entry = self.by_ip.entry(dlna.ip).or_insert_with(|| empty_device(dlna.ip));
        if entry.name.starts_with("手动电视") || entry.name.starts_with("局域网电视") || entry.name.is_empty() {
            entry.name = dlna.friendly_name;
        }
        if entry.brand == BrandSlug::Generic && dlna.brand != BrandSlug::Generic {
            entry.brand = dlna.brand;
        }
        entry.dlna_av_transport = dlna.av_transport_url;
        entry.dlna_rendering_ctrl = dlna.rendering_control_url;
    }

    /// 融合一条 mDNS 发现的服务（HeyoSync TV 或 Android 11+ 无线 ADB）
    pub fn merge_mdns(&mut self, svc: MdnsDiscoveredService) {
        let entry = self.by_ip.entry(svc.ip).or_insert_with(|| empty_device(svc.ip));
        if entry.brand == BrandSlug::Generic && svc.brand != BrandSlug::Generic {
            entry.brand = svc.brand;
        }
        match svc.service_type.as_str() {
            SVC_HEYOSYNC_TV => {
                entry.has_tv_app = true;
                entry.app_online = true;
                if let Some(v) = svc.version {
                    entry.app_version = Some(v);
                }
                if let Some(n) = svc.name {
                    entry.name = n;
                }
            }
            SVC_ADB_TLS_PAIRING => {
                entry.adb_tls_pair = Some(svc.port);
            }
            SVC_ADB_TLS_CONNECT => {
                entry.adb_tls_conn = Some(svc.port);
            }
            _ => {}
        }
    }

    /// 标记该 IP 开放传统 ADB 5555 端口
    pub fn mark_adb_legacy(&mut self, ip: Ipv4Addr, port: u16) {
        let entry = self.by_ip.entry(ip).or_insert_with(|| empty_device(ip));
        entry.adb_legacy_port = Some(port);
    }

    /// 同步设置或清除传统 ADB 端口状态（收到明确 TCP RST 拒绝时清除陈旧开放标记）
    pub fn set_adb_legacy_port(&mut self, ip: Ipv4Addr, port: Option<u16>) -> bool {
        match port {
            Some(p) => {
                let entry = self.by_ip.entry(ip).or_insert_with(|| empty_device(ip));
                if entry.adb_legacy_port != Some(p) {
                    entry.adb_legacy_port = Some(p);
                    self.save_persisted();
                    true
                } else {
                    false
                }
            }
            None => {
                if let Some(entry) = self.by_ip.get_mut(&ip) {
                    if entry.adb_legacy_port.is_some() || entry.adb_authorized {
                        entry.adb_legacy_port = None;
                        if entry.adb_tls_conn.is_none() && entry.adb_tls_pair.is_none() {
                            entry.adb_authorized = false;
                        }
                        self.save_persisted();
                        return true;
                    }
                }
                false
            }
        }
    }

    /// 远程 ADB 部署成功后同步标记已授权状态、活跃端口与 TV 接收端在线
    pub fn mark_adb_authorized(
        &mut self,
        ip: Ipv4Addr,
        legacy_port: Option<u16>,
        tls_conn_port: Option<u16>,
    ) {
        let entry = self.by_ip.entry(ip).or_insert_with(|| empty_device(ip));
        entry.pinned = true;
        entry.adb_authorized = true;
        entry.has_tv_app = true;
        entry.app_online = true;
        if let Some(lp) = legacy_port {
            entry.adb_legacy_port = Some(lp);
        }
        if let Some(tp) = tls_conn_port {
            entry.adb_tls_conn = Some(tp);
        }
        self.save_persisted();
    }

    /// 手动添加并探测一台电视 IP（组播受限兜底）
    pub async fn add_manual_ip(&mut self, ip: Ipv4Addr) -> TvDevice {
        let adb_open = probe_tcp_port(ip, 5555, Duration::from_millis(500)).await;
        let tv_app_open = probe_tcp_port(ip, 19840, Duration::from_millis(500)).await;

        let entry = self.by_ip.entry(ip).or_insert_with(|| empty_device(ip));
        entry.pinned = true;
        if adb_open {
            entry.adb_legacy_port = Some(5555);
        }
        if tv_app_open {
            entry.has_tv_app = true;
            entry.app_online = true;
        }
        let cloned = entry.clone();
        self.save_persisted();
        cloned
    }

    /// 执行一轮全量局域网扫描（SSDP + mDNS + 已知 IP 5555 探活）
    pub async fn refresh_scan(&mut self) -> Vec<TvDevice> {
        for dev in self.by_ip.values_mut() {
            dev.app_online = false;
        }

        let ssdp_fut = scan_ssdp_devices(Duration::from_millis(1600));
        let mdns_fut = tokio::task::spawn_blocking(|| scan_mdns_blocking(Duration::from_millis(1400)));

        let (dlna_list, mdns_res) = tokio::join!(ssdp_fut, mdns_fut);

        for d in dlna_list {
            self.merge_dlna(d);
        }
        if let Ok(mdns_list) = mdns_res {
            for m in mdns_list {
                self.merge_mdns(m);
            }
        }

        // 对所有已发现电视并发轻探 5555 传统 ADB 端口（350ms 快速超时）
        let ips: Vec<Ipv4Addr> = self.by_ip.keys().copied().collect();
        let mut probe_handles = Vec::new();
        for ip in ips {
            probe_handles.push(tokio::spawn(async move {
                (ip, probe_tcp_port(ip, 5555, Duration::from_millis(350)).await)
            }));
        }
        for ph in probe_handles {
            if let Ok((ip, true)) = ph.await {
                self.mark_adb_legacy(ip, 5555);
            }
        }

        self.save_persisted();
        self.list()
    }

    /// 按优先级排序返回全部设备：增强端在线 > 已授权 ADB > DLNA 可用
    pub fn list(&self) -> Vec<TvDevice> {
        let mut items: Vec<TvDevice> = self.by_ip.values().cloned().collect();
        items.sort_by_key(|d| {
            let tier = if d.app_online {
                0
            } else if d.has_tv_app && d.adb_authorized {
                1
            } else if d.dlna_av_transport.is_some() {
                2
            } else {
                3
            };
            (tier, !d.pinned, d.ip)
        });
        items
    }

    pub fn get_by_id(&self, id: &str) -> Option<&TvDevice> {
        self.by_ip.values().find(|d| d.id == id)
    }
}

fn empty_device(ip: Ipv4Addr) -> TvDevice {
    TvDevice {
        id: format!("tv-{}", ip.to_string().replace('.', "-")),
        name: format!("局域网电视 ({ip})"),
        ip,
        brand: BrandSlug::Generic,
        link_hint: "局域网".to_string(),
        has_tv_app: false,
        app_online: false,
        app_version: None,
        adb_legacy_port: None,
        adb_tls_pair: None,
        adb_tls_conn: None,
        adb_authorized: false,
        dlna_av_transport: None,
        dlna_rendering_ctrl: None,
        pinned: false,
    }
}

async fn probe_tcp_port(ip: Ipv4Addr, port: u16, timeout: Duration) -> bool {
    tokio::time::timeout(timeout, tokio::net::TcpStream::connect(SocketAddrV4::new(ip, port)))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_ssdp_mdns_and_adb_for_same_ip_into_single_card() {
        let ip = Ipv4Addr::new(192, 168, 1, 42);
        let mut reg = DeviceRegistry::new_in_memory();

        reg.merge_dlna(DlnaDiscoveredDevice {
            ip,
            location: "http://192.168.1.42:49152/desc.xml".into(),
            udn: Some("uuid:demo".into()),
            friendly_name: "客厅 小米电视".into(),
            manufacturer: "Xiaomi".into(),
            model_name: "MiTV".into(),
            brand: BrandSlug::Xiaomi,
            av_transport_url: Some("http://192.168.1.42:49152/AVTransport".into()),
            rendering_control_url: Some("http://192.168.1.42:49152/RenderingControl".into()),
        });

        reg.merge_mdns(MdnsDiscoveredService {
            ip,
            port: 19840,
            service_type: SVC_HEYOSYNC_TV.into(),
            name: Some("客厅 小米电视 S Pro 75".into()),
            version: Some("1.0.2".into()),
            brand: BrandSlug::Xiaomi,
        });

        reg.mark_adb_legacy(ip, 5555);

        let list = reg.list();
        assert_eq!(list.len(), 1);
        let dev = &list[0];
        assert_eq!(dev.brand, BrandSlug::Xiaomi);
        assert!(dev.app_online);
        assert_eq!(dev.app_version.as_deref(), Some("1.0.2"));
        assert_eq!(dev.adb_legacy_port, Some(5555));
        assert!(dev.dlna_av_transport.is_some());
    }

    #[test]
    fn set_adb_legacy_port_updates_and_clears_cleanly() {
        let ip = Ipv4Addr::new(192, 168, 1, 88);
        let mut reg = DeviceRegistry::new_in_memory();

        assert!(reg.set_adb_legacy_port(ip, Some(5555)));
        assert!(!reg.set_adb_legacy_port(ip, Some(5555)));
        reg.mark_adb_authorized(ip, Some(5555), None);
        assert_eq!(reg.list()[0].adb_legacy_port, Some(5555));
        assert!(reg.list()[0].adb_authorized);

        assert!(reg.set_adb_legacy_port(ip, None));
        assert_eq!(reg.list()[0].adb_legacy_port, None);
        assert!(!reg.list()[0].adb_authorized);
        assert!(!reg.set_adb_legacy_port(ip, None));
    }
}
