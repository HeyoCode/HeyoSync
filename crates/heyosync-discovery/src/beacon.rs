//! HeyoSync TV 局域网 UDP 19839 存活信标监听与热缓存
//!
//! 对接 Android TV 端 `DiscoveryBroadcaster.kt` 每 3 秒广播一次的 JSON 宣告，
//! 用于在路由器拦截 mDNS 组播或 Windows 多网卡异常时实现秒级增强端发现。

use crate::brand_match::match_brand;
use heyosync_core::BrandSlug;
use serde::Deserialize;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::RwLock;

pub const UDP_BEACON_PORT: u16 = 19839;
/// TV 端每 3 秒广播一次，12 秒 TTL 允许连续丢 3 个 UDP 包仍保持稳定在线判定
pub const BEACON_ACTIVE_TTL: Duration = Duration::from_secs(12);

#[derive(Debug, Clone)]
pub struct BeaconDiscoveredDevice {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub name: Option<String>,
    pub version: Option<String>,
    pub version_code: Option<u32>,
    pub brand: BrandSlug,
    pub seen_at: Instant,
}

#[derive(Debug, Deserialize)]
struct RawBeaconPayload {
    app: String,
    #[serde(default)]
    ver: Option<String>,
    #[serde(default)]
    code: Option<u32>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    brand: Option<String>,
    #[serde(default)]
    port: Option<u16>,
}

/// 校验广播源 IPv4 是否为有效的局域网单播主机地址
fn is_valid_source_ip(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !ip.is_link_local()
}

/// 清洗并截断来自局域网广播的设备显示名，剔除控制字符防界面污染
fn sanitize_name(raw: Option<String>) -> Option<String> {
    let cleaned: String = raw?
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 解析来自 HeyoSync TV 的 UDP 19839 JSON 存活宣告报文
pub fn parse_beacon_packet(src_ip: Ipv4Addr, bytes: &[u8]) -> Option<BeaconDiscoveredDevice> {
    if !is_valid_source_ip(src_ip) || bytes.is_empty() || bytes.len() > 2048 {
        return None;
    }
    let payload: RawBeaconPayload = serde_json::from_slice(bytes).ok()?;
    if !payload.app.eq_ignore_ascii_case("heyosync-tv") {
        return None;
    }
    let port = payload.port.unwrap_or(19840);
    if port == 0 {
        return None;
    }
    let name = sanitize_name(payload.name);
    let version = sanitize_name(payload.ver);
    let brand_hint = format!(
        "{} {}",
        payload.brand.as_deref().unwrap_or(""),
        name.as_deref().unwrap_or("")
    );
    let brand = match_brand(&brand_hint);

    Some(BeaconDiscoveredDevice {
        ip: src_ip,
        port,
        name,
        version,
        version_code: payload.code,
        brand,
        seen_at: Instant::now(),
    })
}

fn bind_beacon_socket() -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_reuse_address(true);
    let _ = sock.set_broadcast(true);
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, UDP_BEACON_PORT).into())?;
    let std_udp: std::net::UdpSocket = sock.into();
    UdpSocket::from_std(std_udp)
}

/// 常驻异步 UDP 19839 信标热缓存（待机纯事件阻塞 0 CPU 唤醒，扫描时 0ms 瞬时命中）
#[derive(Default)]
pub struct UdpBeaconCache {
    entries: RwLock<HashMap<Ipv4Addr, BeaconDiscoveredDevice>>,
    listener_running: AtomicBool,
}

impl UdpBeaconCache {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn is_running(&self) -> bool {
        self.listener_running.load(Ordering::Relaxed)
    }

    /// 启动后台常驻 UDP 19839 监听协程（幂等，重复调用仅启动一次）
    pub fn start_background(self: &Arc<Self>) -> bool {
        if self
            .listener_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return true;
        }

        let udp = match bind_beacon_socket() {
            Ok(s) => s,
            Err(e) => {
                self.listener_running.store(false, Ordering::SeqCst);
                tracing::warn!("绑定 UDP {UDP_BEACON_PORT} 电视信标监听端口失败: {e}");
                return false;
            }
        };

        let cache = Arc::clone(self);
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                match udp.recv_from(&mut buf).await {
                    Ok((n, SocketAddr::V4(src))) => {
                        if let Some(dev) = parse_beacon_packet(*src.ip(), &buf[..n]) {
                            let mut map = cache.entries.write().await;
                            map.insert(dev.ip, dev);
                            if map.len() > 64 {
                                map.retain(|_, v| v.seen_at.elapsed() <= BEACON_ACTIVE_TTL * 2);
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::debug!("UDP {UDP_BEACON_PORT} 信标接收异常: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        });
        true
    }

    /// 返回所有仍在活跃 TTL 内的 TV 信标，并顺手清理超时条目
    pub async fn snapshot_active(&self) -> Vec<BeaconDiscoveredDevice> {
        let mut map = self.entries.write().await;
        map.retain(|_, v| v.seen_at.elapsed() <= BEACON_ACTIVE_TTL);
        map.values().cloned().collect()
    }

    /// 手动插入一条记录（供单元测试与内部模拟使用）
    #[cfg(test)]
    pub async fn insert_for_test(&self, dev: BeaconDiscoveredDevice) {
        self.entries.write().await.insert(dev.ip, dev);
    }
}

/// 一次性短窗口监听 UDP 19839 电视存活信标（无常驻监听器时的兜底入口）
pub async fn scan_udp_beacons(timeout: Duration) -> Vec<BeaconDiscoveredDevice> {
    let Ok(udp) = bind_beacon_socket() else {
        return Vec::new();
    };
    let mut found: HashMap<Ipv4Addr, BeaconDiscoveredDevice> = HashMap::new();
    let mut buf = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, udp.recv_from(&mut buf)).await {
            Ok(Ok((n, SocketAddr::V4(src)))) => {
                if let Some(dev) = parse_beacon_packet(*src.ip(), &buf[..n]) {
                    found.insert(dev.ip, dev);
                }
            }
            _ => break,
        }
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_tv_beacon_and_rejects_noise_or_invalid_ips() {
        let raw = br#"{"app":"heyosync-tv","ver":"0.1.8","code":9,"name":"Xiaomi MiTV4","brand":"xiaomi xiaomi","port":19840}"#;
        let dev = parse_beacon_packet(Ipv4Addr::new(192, 168, 5, 27), raw)
            .expect("should parse valid beacon");
        assert_eq!(dev.ip, Ipv4Addr::new(192, 168, 5, 27));
        assert_eq!(dev.port, 19840);
        assert_eq!(dev.brand, BrandSlug::Xiaomi);
        assert_eq!(dev.version.as_deref(), Some("0.1.8"));
        assert_eq!(dev.version_code, Some(9));
        assert_eq!(dev.name.as_deref(), Some("Xiaomi MiTV4"));

        // 非 HeyoSync 应用包应被忽略
        assert!(parse_beacon_packet(Ipv4Addr::new(192, 168, 5, 27), br#"{"app":"other"}"#).is_none());
        // 回环或未指定来源 IP 应被拒绝
        assert!(parse_beacon_packet(Ipv4Addr::LOCALHOST, raw).is_none());
        assert!(parse_beacon_packet(Ipv4Addr::UNSPECIFIED, raw).is_none());
    }

    #[tokio::test]
    async fn beacon_cache_expires_stale_entries() {
        let cache = UdpBeaconCache::new();
        cache
            .insert_for_test(BeaconDiscoveredDevice {
                ip: Ipv4Addr::new(192, 168, 5, 27),
                port: 19840,
                name: Some("客厅电视".into()),
                version: Some("0.1.8".into()),
                version_code: Some(9),
                brand: BrandSlug::Xiaomi,
                seen_at: Instant::now(),
            })
            .await;
        cache
            .insert_for_test(BeaconDiscoveredDevice {
                ip: Ipv4Addr::new(192, 168, 5, 23),
                port: 19840,
                name: Some("离线旧电视".into()),
                version: Some("0.1.4".into()),
                version_code: Some(5),
                brand: BrandSlug::Xiaomi,
                seen_at: Instant::now() - Duration::from_secs(30),
            })
            .await;

        let active = cache.snapshot_active().await;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].ip, Ipv4Addr::new(192, 168, 5, 27));
    }
}
