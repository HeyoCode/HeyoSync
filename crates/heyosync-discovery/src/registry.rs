//! 统一设备注册表：按 IPv4 与 UPnP UDN 去重融合 SSDP / mDNS / UDP 19839 信标 / ADB 5555 / 手动添加设备并持久化

use crate::beacon::{scan_udp_beacons, BeaconDiscoveredDevice, UdpBeaconCache};
use crate::mdns::{
    scan_mdns_blocking, MdnsDiscoveredService, SVC_ADB_TLS_CONNECT, SVC_ADB_TLS_PAIRING,
    SVC_HEYOSYNC_TV,
};
use crate::ssdp::{probe_ssdp_unicast, scan_ssdp_devices, DlnaDiscoveredDevice};
use heyosync_core::{BrandSlug, TvDevice};
use std::collections::{BTreeMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const MANUAL_TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(650);
const UNICAST_SSDP_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_TCP_PROBE_TARGETS: usize = 64;

/// 供无锁后台扫描使用的已知设备轻快照
#[derive(Debug, Clone)]
pub struct KnownScanTarget {
    pub ip: Ipv4Addr,
    pub dlna_location: Option<String>,
}

/// 一轮局域网全量扫描的原始观测结果（完全不持有注册表锁生成）
#[derive(Debug, Default)]
pub struct ScanOutcome {
    pub dlna: Vec<DlnaDiscoveredDevice>,
    pub mdns: Vec<MdnsDiscoveredService>,
    pub beacons: Vec<BeaconDiscoveredDevice>,
    pub tcp_5555_open: HashSet<Ipv4Addr>,
    pub tcp_19840_open: HashSet<Ipv4Addr>,
}

/// 单台手动添加 IP 的无锁探测结果
#[derive(Debug)]
pub struct ManualProbeOutcome {
    pub ip: Ipv4Addr,
    pub adb_open: bool,
    pub tv_app_open: bool,
    pub dlna: Option<DlnaDiscoveredDevice>,
}

/// 严格校验手动输入的电视 IPv4 地址（拒绝回环、未指定、广播、组播与链路本地地址）
pub fn validate_manual_tv_ip(raw: &str) -> Result<Ipv4Addr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入电视的局域网 IPv4 地址（例如 192.168.1.42）".to_string());
    }
    if trimmed.contains(':') {
        return Err("请输入纯局域网 IPv4 地址，无需填写端口号（例如 192.168.1.42）".to_string());
    }
    let ip: Ipv4Addr = trimmed
        .parse()
        .map_err(|_| "请输入有效的局域网 IPv4 地址（例如 192.168.1.42）".to_string())?;
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_link_local()
    {
        return Err(format!(
            "{ip} 不是有效的局域网设备地址（不能为回环、广播、组播或链路本地地址）"
        ));
    }
    Ok(ip)
}

/// 无锁执行一轮全量局域网扫描（SSDP + mDNS + UDP 19839 信标 + 单播 DLNA 复验 + TCP 5555/19840 探活）
pub async fn execute_lan_scan(
    known_targets: Vec<KnownScanTarget>,
    preferred_lan_ip: Option<Ipv4Addr>,
    beacon_cache: Option<Arc<UdpBeaconCache>>,
) -> ScanOutcome {
    let known_ips: Vec<Ipv4Addr> = known_targets
        .iter()
        .take(MAX_TCP_PROBE_TARGETS)
        .map(|t| t.ip)
        .collect();

    // 第一阶段：并发执行组播 SSDP、物理网卡 mDNS、UDP 19839 信标读取，以及已知 IP 的 TCP 5555/19840 探活
    let ssdp_fut = scan_ssdp_devices(Duration::from_millis(1500), preferred_lan_ip);
    let mdns_fut = tokio::task::spawn_blocking(move || {
        scan_mdns_blocking(Duration::from_millis(1350), preferred_lan_ip)
    });
    let beacon_fut = async move {
        if let Some(cache) = beacon_cache {
            if cache.is_running() {
                return cache.snapshot_active().await;
            }
        }
        scan_udp_beacons(Duration::from_millis(1350)).await
    };
    let known_tcp_fut = probe_tcp_batch(&known_ips, TCP_PROBE_TIMEOUT);

    let (mut dlna_list, mdns_res, beacons, (mut open_5555, mut open_19840)) =
        tokio::join!(ssdp_fut, mdns_fut, beacon_fut, known_tcp_fut);

    let mdns = mdns_res.unwrap_or_default();

    // 汇总第一阶段新发现的 IP，补跑 TCP 5555 & 19840 探活（不重复探测已知 IP）
    let known_set: HashSet<Ipv4Addr> = known_ips.iter().copied().collect();
    let mut newly_discovered_ips: Vec<Ipv4Addr> = Vec::new();
    let mut seen_new: HashSet<Ipv4Addr> = HashSet::new();
    for ip in dlna_list
        .iter()
        .map(|d| d.ip)
        .chain(mdns.iter().map(|m| m.ip))
        .chain(beacons.iter().map(|b| b.ip))
    {
        if !known_set.contains(&ip) && seen_new.insert(ip) && newly_discovered_ips.len() < MAX_TCP_PROBE_TARGETS {
            newly_discovered_ips.push(ip);
        }
    }

    // 针对已知设备但本轮组播 SSDP 未返回的 IP，执行单播 SSDP / 缓存 location 复验（兜底禁组播路由器）
    let ssdp_ips: HashSet<Ipv4Addr> = dlna_list.iter().map(|d| d.ip).collect();
    let missed_known: Vec<KnownScanTarget> = known_targets
        .into_iter()
        .filter(|t| !ssdp_ips.contains(&t.ip))
        .take(16)
        .collect();

    let new_tcp_fut = probe_tcp_batch(&newly_discovered_ips, TCP_PROBE_TIMEOUT);
    let unicast_ssdp_fut = async move {
        let mut handles = Vec::with_capacity(missed_known.len());
        for t in missed_known {
            handles.push(tokio::spawn(async move {
                probe_ssdp_unicast(t.ip, t.dlna_location.as_deref(), UNICAST_SSDP_TIMEOUT).await
            }));
        }
        let mut recovered = Vec::new();
        for h in handles {
            if let Ok(Some(dev)) = h.await {
                recovered.push(dev);
            }
        }
        recovered
    };

    let ((new_5555, new_19840), recovered_dlna) = tokio::join!(new_tcp_fut, unicast_ssdp_fut);
    open_5555.extend(new_5555);
    open_19840.extend(new_19840);
    dlna_list.extend(recovered_dlna);

    ScanOutcome {
        dlna: dlna_list,
        mdns,
        beacons,
        tcp_5555_open: open_5555,
        tcp_19840_open: open_19840,
    }
}

/// 无锁定向探测手动添加的单台电视 IP（并发探测 5555 + 19840 + 单播 SSDP）
pub async fn probe_manual_ip(
    ip: Ipv4Addr,
    cached_location: Option<String>,
) -> ManualProbeOutcome {
    let adb_fut = probe_tcp_port(ip, 5555, MANUAL_TCP_PROBE_TIMEOUT);
    let tv_fut = probe_tcp_port(ip, 19840, MANUAL_TCP_PROBE_TIMEOUT);
    let ssdp_fut = probe_ssdp_unicast(ip, cached_location.as_deref(), Duration::from_millis(900));
    let (adb_open, tv_app_open, dlna) = tokio::join!(adb_fut, tv_fut, ssdp_fut);
    ManualProbeOutcome {
        ip,
        adb_open,
        tv_app_open,
        dlna,
    }
}

async fn probe_tcp_batch(ips: &[Ipv4Addr], timeout: Duration) -> (HashSet<Ipv4Addr>, HashSet<Ipv4Addr>) {
    let mut handles = Vec::with_capacity(ips.len());
    for &ip in ips {
        handles.push(tokio::spawn(async move {
            let (p5555, p19840) = tokio::join!(
                probe_tcp_port(ip, 5555, timeout),
                probe_tcp_port(ip, 19840, timeout)
            );
            (ip, p5555, p19840)
        }));
    }
    let mut open_5555 = HashSet::new();
    let mut open_19840 = HashSet::new();
    for h in handles {
        if let Ok((ip, p5555, p19840)) = h.await {
            if p5555 {
                open_5555.insert(ip);
            }
            if p19840 {
                open_19840.insert(ip);
            }
        }
    }
    (open_5555, open_19840)
}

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
                // 启动时重置全部易变在线状态，待真实扫描确认，杜绝历史缓存冒充在线
                reset_ephemeral_state(&mut dev);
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

    /// 瞬间提取当前已知 IP 与缓存的 DLNA LOCATION，供无锁后台扫描使用
    pub fn snapshot_scan_targets(&self) -> Vec<KnownScanTarget> {
        self.by_ip
            .values()
            .map(|d| KnownScanTarget {
                ip: d.ip,
                dlna_location: d.dlna_location.clone(),
            })
            .collect()
    }

    pub fn cached_dlna_location(&self, ip: Ipv4Addr) -> Option<String> {
        self.by_ip.get(&ip).and_then(|d| d.dlna_location.clone())
    }

    /// 若同一 UDN 设备因 DHCP 更换了新 IP 且旧 IP 本轮未在线，则自动将持久化属性迁移至新 IP 并移除旧幽灵项
    fn migrate_stale_ip_by_udn(
        &mut self,
        new_ip: Ipv4Addr,
        udn: &str,
        online_ips: &HashSet<Ipv4Addr>,
    ) {
        let stale_ip = self
            .by_ip
            .iter()
            .find(|(&ip, dev)| {
                ip != new_ip
                    && !online_ips.contains(&ip)
                    && dev.udn.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(udn))
            })
            .map(|(&ip, _)| ip);

        let Some(old_ip) = stale_ip else { return };
        let Some(old_dev) = self.by_ip.remove(&old_ip) else {
            return;
        };

        let entry = self
            .by_ip
            .entry(new_ip)
            .or_insert_with(|| empty_device(new_ip));
        entry.pinned |= old_dev.pinned;
        entry.adb_authorized |= old_dev.adb_authorized;
        entry.has_tv_app |= old_dev.has_tv_app;
        if entry.app_version.is_none() {
            entry.app_version = old_dev.app_version;
        }
        if is_placeholder_name(&entry.name) && !is_placeholder_name(&old_dev.name) {
            entry.name = old_dev.name;
        }
        if entry.brand == BrandSlug::Generic && old_dev.brand != BrandSlug::Generic {
            entry.brand = old_dev.brand;
        }
    }

    /// 融合一条 SSDP 发现的 DLNA 电视能力
    pub fn merge_dlna(&mut self, dlna: DlnaDiscoveredDevice) {
        let entry = self
            .by_ip
            .entry(dlna.ip)
            .or_insert_with(|| empty_device(dlna.ip));
        entry.online = true;
        apply_dlna_friendly_name(entry, &dlna.friendly_name);
        if entry.brand == BrandSlug::Generic && dlna.brand != BrandSlug::Generic {
            entry.brand = dlna.brand;
        }
        if dlna.udn.is_some() {
            entry.udn = dlna.udn;
        }
        entry.dlna_location = Some(dlna.location);
        entry.dlna_av_transport = dlna.av_transport_url;
        entry.dlna_rendering_ctrl = dlna.rendering_control_url;
    }

    /// 融合一条 mDNS 发现的服务（HeyoSync TV 或 Android 11+ 无线 ADB）
    pub fn merge_mdns(&mut self, svc: MdnsDiscoveredService) {
        let entry = self
            .by_ip
            .entry(svc.ip)
            .or_insert_with(|| empty_device(svc.ip));
        entry.online = true;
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
                    apply_tv_app_name(entry, &n);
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

    /// 融合一条来自 HeyoSync TV 的 UDP 19839 存活信标
    pub fn merge_beacon(&mut self, beacon: BeaconDiscoveredDevice) {
        let entry = self
            .by_ip
            .entry(beacon.ip)
            .or_insert_with(|| empty_device(beacon.ip));
        entry.online = true;
        entry.has_tv_app = true;
        entry.app_online = true;
        if entry.brand == BrandSlug::Generic && beacon.brand != BrandSlug::Generic {
            entry.brand = beacon.brand;
        }
        if let Some(v) = beacon.version {
            entry.app_version = Some(v);
        }
        if let Some(n) = beacon.name {
            apply_tv_app_name(entry, &n);
        }
    }

    /// 标记该 IP 开放传统 ADB 5555 端口
    pub fn mark_adb_legacy(&mut self, ip: Ipv4Addr, port: u16) {
        let entry = self.by_ip.entry(ip).or_insert_with(|| empty_device(ip));
        entry.online = true;
        entry.adb_legacy_port = Some(port);
    }

    /// 同步设置或清除传统 ADB 端口状态（收到明确 TCP RST 拒绝时清除陈旧开放标记）
    pub fn set_adb_legacy_port(&mut self, ip: Ipv4Addr, port: Option<u16>) -> bool {
        match port {
            Some(p) => {
                let entry = self.by_ip.entry(ip).or_insert_with(|| empty_device(ip));
                let changed = entry.adb_legacy_port != Some(p) || !entry.online;
                entry.adb_legacy_port = Some(p);
                entry.online = true;
                if changed {
                    self.save_persisted();
                }
                changed
            }
            None => {
                if let Some(entry) = self.by_ip.get_mut(&ip) {
                    if entry.adb_legacy_port.is_some() {
                        entry.adb_legacy_port = None;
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
        entry.online = true;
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

    /// 应用单台手动 IP 的无锁探测结果（精准同步实测在线态并持久化）
    pub fn apply_manual_probe(&mut self, outcome: ManualProbeOutcome) -> TvDevice {
        let online_set: HashSet<Ipv4Addr> = if outcome.adb_open
            || outcome.tv_app_open
            || outcome.dlna.is_some()
        {
            HashSet::from([outcome.ip])
        } else {
            HashSet::new()
        };

        if let Some(ref dlna) = outcome.dlna {
            if let Some(ref udn) = dlna.udn {
                self.migrate_stale_ip_by_udn(dlna.ip, udn, &online_set);
            }
        }

        {
            let entry = self
                .by_ip
                .entry(outcome.ip)
                .or_insert_with(|| empty_device(outcome.ip));
            entry.pinned = true;
            entry.adb_legacy_port = outcome.adb_open.then_some(5555);
            entry.app_online = outcome.tv_app_open;
            if outcome.tv_app_open {
                entry.has_tv_app = true;
            }
            if outcome.dlna.is_none() {
                entry.dlna_av_transport = None;
                entry.dlna_rendering_ctrl = None;
            }
            entry.online = outcome.adb_open || outcome.tv_app_open || outcome.dlna.is_some();
        }

        if let Some(dlna) = outcome.dlna {
            self.merge_dlna(dlna);
        }

        let cloned = self
            .by_ip
            .get(&outcome.ip)
            .cloned()
            .unwrap_or_else(|| empty_device(outcome.ip));
        self.save_persisted();
        cloned
    }

    /// 手动添加并探测一台电视 IP（便捷入口，内部使用无锁探测 + 精准合入）
    pub async fn add_manual_ip(&mut self, ip: Ipv4Addr) -> TvDevice {
        let cached_loc = self.cached_dlna_location(ip);
        let outcome = probe_manual_ip(ip, cached_loc).await;
        self.apply_manual_probe(outcome)
    }

    /// 移除指定设备 ID（支持清理离线历史/输错 IP），并立即持久化
    pub fn remove_device(&mut self, id: &str) -> bool {
        let target_ip = self
            .by_ip
            .iter()
            .find(|(_, d)| d.id == id)
            .map(|(&ip, _)| ip);
        if let Some(ip) = target_ip {
            self.by_ip.remove(&ip);
            self.save_persisted();
            true
        } else {
            false
        }
    }

    /// 将无锁扫描结果合并入注册表：彻底清空陈旧状态、执行 UDN 跨 IP 去重、淘汰临时离线设备并排序返回
    pub fn apply_scan_outcome(&mut self, outcome: ScanOutcome) -> Vec<TvDevice> {
        let mut online_ips: HashSet<Ipv4Addr> = HashSet::new();
        for d in &outcome.dlna {
            online_ips.insert(d.ip);
        }
        for m in &outcome.mdns {
            online_ips.insert(m.ip);
        }
        for b in &outcome.beacons {
            online_ips.insert(b.ip);
        }
        online_ips.extend(outcome.tcp_5555_open.iter().copied());
        online_ips.extend(outcome.tcp_19840_open.iter().copied());

        // 1. 先彻底重置所有现有条目的易变运行态，杜绝陈旧 DLNA / ADB:5555 / 动态 TLS 端口继续谎报在线
        for dev in self.by_ip.values_mut() {
            reset_ephemeral_state(dev);
        }

        // 2. 融合 SSDP 发现结果（若同 UDN 设备已换新 IP 且旧 IP 离线，自动迁移合并并移除旧幽灵）
        for d in outcome.dlna {
            if let Some(ref udn) = d.udn {
                self.migrate_stale_ip_by_udn(d.ip, udn, &online_ips);
            }
            self.merge_dlna(d);
        }

        // 3. 融合 mDNS 与 UDP 19839 信标发现结果
        for m in outcome.mdns {
            self.merge_mdns(m);
        }
        for b in outcome.beacons {
            self.merge_beacon(b);
        }

        // 4. 融合本轮实测 TCP 5555 与 19840 探活结果（未开放的自动保持 None/false）
        for ip in outcome.tcp_5555_open {
            self.mark_adb_legacy(ip, 5555);
        }
        for ip in outcome.tcp_19840_open {
            let entry = self.by_ip.entry(ip).or_insert_with(|| empty_device(ip));
            entry.online = true;
            entry.has_tv_app = true;
            entry.app_online = true;
        }

        // 5. 淘汰已离线且非持久固定的临时发现设备；历史固定设备保留但标明 online = false
        self.by_ip
            .retain(|_, dev| dev.online || dev.pinned || dev.adb_authorized);

        self.save_persisted();
        self.list()
    }

    /// 便捷入口：执行一轮全量局域网扫描并同步注册表
    pub async fn refresh_scan(&mut self) -> Vec<TvDevice> {
        let targets = self.snapshot_scan_targets();
        let outcome = execute_lan_scan(targets, None, None).await;
        self.apply_scan_outcome(outcome)
    }

    /// 按优先级排序返回全部设备：增强端在线 > 在线可唤醒 > 在线 DLNA > 其他在线 > 离线已保存
    pub fn list(&self) -> Vec<TvDevice> {
        let mut items: Vec<TvDevice> = self.by_ip.values().cloned().collect();
        items.sort_by_key(|d| {
            let tier = if !d.online {
                4
            } else if d.app_online {
                0
            } else if d.has_tv_app
                && d.adb_authorized
                && (d.adb_legacy_port.is_some() || d.adb_tls_conn.is_some())
            {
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

/// 清空易变运行态（保留 name / brand / udn / dlna_location / pinned / adb_authorized / has_tv_app / app_version）
fn reset_ephemeral_state(dev: &mut TvDevice) {
    dev.online = false;
    dev.app_online = false;
    dev.adb_legacy_port = None;
    dev.adb_tls_pair = None;
    dev.adb_tls_conn = None;
    dev.dlna_av_transport = None;
    dev.dlna_rendering_ctrl = None;
}

fn is_placeholder_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty()
        || trimmed.starts_with("手动电视")
        || trimmed.starts_with("局域网电视")
        || trimmed.starts_with("DLNA 电视")
        || trimmed.eq_ignore_ascii_case("HeyoSync TV")
}

/// 判断名称是否形如纯英文厂商+型号（例如 "Xiaomi MiTV4" / "Hisense VIDAA_TV"），缺乏房间辨识度
fn looks_like_generic_model_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
}

/// DLNA friendlyName 合并策略：支持覆盖占位名，并将历史被覆盖的泛化型号名恢复为更具辨识度的用户友好名（如「客厅的小米电视」）
fn apply_dlna_friendly_name(entry: &mut TvDevice, friendly: &str) {
    let cleaned = friendly.trim();
    if is_placeholder_name(cleaned) {
        if is_placeholder_name(&entry.name) && !cleaned.is_empty() {
            entry.name = cleaned.to_string();
        }
        return;
    }
    if is_placeholder_name(&entry.name)
        || (looks_like_generic_model_name(&entry.name) && !looks_like_generic_model_name(cleaned))
    {
        entry.name = cleaned.to_string();
    }
}

/// TV 端 mDNS / UDP 信标名称合并策略：仅填充占位名，绝不用泛化型号名（如 Xiaomi MiTV4）覆盖已有友好名
fn apply_tv_app_name(entry: &mut TvDevice, tv_name: &str) {
    let cleaned = tv_name.trim();
    if cleaned.is_empty() {
        return;
    }
    if is_placeholder_name(&entry.name)
        || (looks_like_generic_model_name(&entry.name) && !looks_like_generic_model_name(cleaned))
    {
        entry.name = cleaned.to_string();
    }
}

fn empty_device(ip: Ipv4Addr) -> TvDevice {
    TvDevice {
        id: format!("tv-{}", ip.to_string().replace('.', "-")),
        name: format!("局域网电视 ({ip})"),
        ip,
        brand: BrandSlug::Generic,
        link_hint: "局域网".to_string(),
        online: false,
        udn: None,
        dlna_location: None,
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
    tokio::time::timeout(
        timeout,
        tokio::net::TcpStream::connect(SocketAddrV4::new(ip, port)),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_ssdp_mdns_and_adb_for_same_ip_into_single_card_and_preserves_friendly_name() {
        let ip = Ipv4Addr::new(192, 168, 1, 42);
        let mut reg = DeviceRegistry::new_in_memory();

        reg.merge_dlna(DlnaDiscoveredDevice {
            ip,
            location: "http://192.168.1.42:49152/desc.xml".into(),
            udn: Some("uuid:demo".into()),
            friendly_name: "客厅的小米电视".into(),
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
            name: Some("Xiaomi MiTV4".into()),
            version: Some("1.0.2".into()),
            brand: BrandSlug::Xiaomi,
        });

        reg.mark_adb_legacy(ip, 5555);

        let list = reg.list();
        assert_eq!(list.len(), 1);
        let dev = &list[0];
        assert!(dev.online);
        assert_eq!(dev.name, "客厅的小米电视", "mDNS 通用型号名不应覆盖用户友好名");
        assert_eq!(dev.brand, BrandSlug::Xiaomi);
        assert!(dev.app_online);
        assert_eq!(dev.app_version.as_deref(), Some("1.0.2"));
        assert_eq!(dev.adb_legacy_port, Some(5555));
        assert!(dev.dlna_av_transport.is_some());
    }

    #[test]
    fn apply_scan_outcome_clears_stale_adb_dlna_and_prunes_ephemeral_offline() {
        let ip_online = Ipv4Addr::new(192, 168, 5, 27);
        let ip_pinned_offline = Ipv4Addr::new(192, 168, 5, 23);
        let ip_temp_offline = Ipv4Addr::new(192, 168, 5, 99);

        let mut reg = DeviceRegistry::new_in_memory();
        // 模拟历史陈旧缓存：三台设备原先都带着 DLNA 和 ADB:5555
        reg.mark_adb_authorized(ip_online, Some(5555), None);
        reg.by_ip.get_mut(&ip_online).unwrap().name = "Xiaomi MiTV4".into();

        reg.mark_adb_authorized(ip_pinned_offline, Some(5555), None);
        reg.by_ip.get_mut(&ip_pinned_offline).unwrap().dlna_av_transport =
            Some("http://192.168.5.23:49152/avt".into());

        reg.mark_adb_legacy(ip_temp_offline, 5555); // 未 pinned 的临时设备

        // 本轮真实扫描：仅 .27 的 DLNA 在线（5555 已关），.23 与 .99 均离线
        let list = reg.apply_scan_outcome(ScanOutcome {
            dlna: vec![DlnaDiscoveredDevice {
                ip: ip_online,
                location: "http://192.168.5.27:49152/description.xml".into(),
                udn: Some("uuid:17350280-0350-9600-0000-E037BFD97E6A".into()),
                friendly_name: "客厅的小米电视".into(),
                manufacturer: "Xiaomi".into(),
                model_name: "hyperDLNA".into(),
                brand: BrandSlug::Xiaomi,
                av_transport_url: Some("http://192.168.5.27:49152/smartshare/render/avt_control".into()),
                rendering_control_url: Some("http://192.168.5.27:49152/smartshare/render/rc_control".into()),
            }],
            ..ScanOutcome::default()
        });

        assert_eq!(list.len(), 2, "临时离线设备 .99 应自动清除，固定离线设备 .23 保留并沉底");
        assert_eq!(list[0].ip, ip_online);
        assert!(list[0].online);
        assert_eq!(list[0].name, "客厅的小米电视", "历史泛化型号名应自动恢复为友好名");
        assert_eq!(list[0].adb_legacy_port, None, "已关闭的 5555 端口必须清除");
        assert!(list[0].dlna_av_transport.is_some());

        assert_eq!(list[1].ip, ip_pinned_offline);
        assert!(!list[1].online);
        assert_eq!(list[1].adb_legacy_port, None, "离线设备不得继续挂着陈旧 ADB:5555");
        assert_eq!(list[1].dlna_av_transport, None, "离线设备不得继续挂着陈旧 DLNA");
    }

    #[test]
    fn migrates_same_udn_device_when_dhcp_changes_ip() {
        let old_ip = Ipv4Addr::new(192, 168, 5, 23);
        let new_ip = Ipv4Addr::new(192, 168, 5, 27);
        let udn = "uuid:17350280-0350-9600-0000-E037BFD97E6A";

        let mut reg = DeviceRegistry::new_in_memory();
        reg.merge_dlna(DlnaDiscoveredDevice {
            ip: old_ip,
            location: "http://192.168.5.23:49152/description.xml".into(),
            udn: Some(udn.into()),
            friendly_name: "客厅的小米电视".into(),
            manufacturer: "Xiaomi".into(),
            model_name: "hyperDLNA".into(),
            brand: BrandSlug::Xiaomi,
            av_transport_url: Some("http://192.168.5.23:49152/avt".into()),
            rendering_control_url: None,
        });
        reg.mark_adb_authorized(old_ip, Some(5555), None);

        // 电视 DHCP 换 IP 到 .27，旧 .23 不再响应
        let list = reg.apply_scan_outcome(ScanOutcome {
            dlna: vec![DlnaDiscoveredDevice {
                ip: new_ip,
                location: "http://192.168.5.27:49152/description.xml".into(),
                udn: Some(udn.into()),
                friendly_name: "客厅的小米电视".into(),
                manufacturer: "Xiaomi".into(),
                model_name: "hyperDLNA".into(),
                brand: BrandSlug::Xiaomi,
                av_transport_url: Some("http://192.168.5.27:49152/avt".into()),
                rendering_control_url: None,
            }],
            ..ScanOutcome::default()
        });

        assert_eq!(list.len(), 1, "同一 UDN 换 IP 后应合并迁移，不产生重复幽灵设备");
        assert_eq!(list[0].ip, new_ip);
        assert!(list[0].pinned);
        assert!(list[0].adb_authorized);
        assert!(list[0].has_tv_app);
    }

    #[test]
    fn validates_manual_ip_and_removes_device_cleanly() {
        assert!(validate_manual_tv_ip("192.168.5.27").is_ok());
        assert!(validate_manual_tv_ip("192.168.5.27:5555").is_err());
        assert!(validate_manual_tv_ip("127.0.0.1").is_err());
        assert!(validate_manual_tv_ip("0.0.0.0").is_err());
        assert!(validate_manual_tv_ip("255.255.255.255").is_err());
        assert!(validate_manual_tv_ip("239.255.255.250").is_err());
        assert!(validate_manual_tv_ip("169.254.1.10").is_err());

        let mut reg = DeviceRegistry::new_in_memory();
        let ip = Ipv4Addr::new(192, 168, 5, 23);
        reg.mark_adb_authorized(ip, Some(5555), None);
        let id = reg.list()[0].id.clone();
        assert!(reg.remove_device(&id));
        assert!(reg.list().is_empty());
        assert!(!reg.remove_device(&id));
    }

    #[test]
    fn set_adb_legacy_port_updates_and_clears_without_wiping_history_auth() {
        let ip = Ipv4Addr::new(192, 168, 1, 88);
        let mut reg = DeviceRegistry::new_in_memory();

        assert!(reg.set_adb_legacy_port(ip, Some(5555)));
        assert!(!reg.set_adb_legacy_port(ip, Some(5555)));
        reg.mark_adb_authorized(ip, Some(5555), None);
        assert_eq!(reg.list()[0].adb_legacy_port, Some(5555));
        assert!(reg.list()[0].adb_authorized);

        assert!(reg.set_adb_legacy_port(ip, None));
        assert_eq!(reg.list()[0].adb_legacy_port, None);
        // 端口临时关闭时保留历史授权标记（便于电视重开调试后无需再配），但不再误判端口开放
        assert!(reg.list()[0].adb_authorized);
        assert!(!reg.set_adb_legacy_port(ip, None));
    }

    #[test]
    fn deserializes_legacy_devices_json_and_resets_ephemeral_fields() {
        let legacy_json = r#"[
          {
            "id": "tv-192-168-5-23",
            "name": "Xiaomi MiTV4",
            "ip": "192.168.5.23",
            "brand": "xiaomi",
            "linkHint": "局域网",
            "hasTvApp": true,
            "appOnline": true,
            "appVersion": "0.1.4",
            "adbLegacyPort": 5555,
            "adbTlsPair": 37123,
            "adbTlsConn": 41823,
            "adbAuthorized": false,
            "dlnaAvTransport": "http://192.168.5.23:49152/smartshare/render/avt_control",
            "dlnaRenderingCtrl": "http://192.168.5.23:49152/smartshare/render/rc_control",
            "pinned": true
          }
        ]"#;

        let parsed: Vec<TvDevice> =
            serde_json::from_str(legacy_json).expect("legacy devices.json must deserialize");
        assert_eq!(parsed.len(), 1);
        let mut dev = parsed.into_iter().next().unwrap();
        reset_ephemeral_state(&mut dev);

        assert!(!dev.online);
        assert!(!dev.app_online);
        assert_eq!(dev.adb_legacy_port, None);
        assert_eq!(dev.adb_tls_pair, None);
        assert_eq!(dev.adb_tls_conn, None);
        assert_eq!(dev.dlna_av_transport, None);
        assert_eq!(dev.dlna_rendering_ctrl, None);
        assert!(dev.pinned);
        assert!(dev.has_tv_app);
    }

    #[tokio::test]
    #[ignore = "需要真实局域网环境，仅用于人工实网烟测"]
    async fn real_lan_scan_smoke_check() {
        let nics = crate::net_iface::list_lan_interfaces();
        println!("=== ACTIVE LAN INTERFACES ({}) ===", nics.len());
        for nic in &nics {
            println!(
                "  name={:?} ip={} mask={} virtual={} wired={} score={}",
                nic.name, nic.ip, nic.netmask, nic.is_virtual, nic.is_wired_hint, nic.score
            );
        }

        // 在纯内存中加载现有 devices.json 模拟真实升级后首次扫描（绝不覆写本机文件）
        let mut reg = DeviceRegistry::new_in_memory();
        if let Some(path) = dirs::data_local_dir().map(|d| d.join("HeyoSync").join("devices.json"))
        {
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Ok(saved) = serde_json::from_str::<Vec<TvDevice>>(&raw) {
                    for mut dev in saved {
                        reset_ephemeral_state(&mut dev);
                        reg.by_ip.insert(dev.ip, dev);
                    }
                }
            }
        }

        let started = std::time::Instant::now();
        let targets = reg.snapshot_scan_targets();
        let outcome = execute_lan_scan(targets, None, None).await;
        let list = reg.apply_scan_outcome(outcome);
        println!(
            "=== REAL LAN SCAN DONE in {}ms (total={}, online={}) ===",
            started.elapsed().as_millis(),
            list.len(),
            list.iter().filter(|d| d.online).count()
        );
        for dev in &list {
            println!(
                "  id={} name={:?} ip={} brand={:?} online={} app_online={} dlna={} adb5555={:?} udn={:?}",
                dev.id,
                dev.name,
                dev.ip,
                dev.brand,
                dev.online,
                dev.app_online,
                dev.dlna_av_transport.is_some(),
                dev.adb_legacy_port,
                dev.udn
            );
        }
    }
}
