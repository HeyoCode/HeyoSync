//! SSDP 局域网 DLNA / UPnP MediaRenderer 发现、单播定向探测与设备描述 XML 安全解析

use crate::brand_match::match_brand;
use crate::net_iface::scan_bind_ips;
use heyosync_core::BrandSlug;
use quick_xml::events::Event;
use quick_xml::Reader;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

const SSDP_MULTICAST: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;
/// 限制单个设备描述 XML 最大体积为 256 KiB，防止异常/恶意设备流式撑爆内存
const MAX_DESC_XML_BYTES: usize = 256 * 1024;
const XML_FETCH_TIMEOUT: Duration = Duration::from_millis(2000);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DlnaDiscoveredDevice {
    pub ip: Ipv4Addr,
    pub location: String,
    pub udn: Option<String>,
    pub friendly_name: String,
    pub manufacturer: String,
    pub model_name: String,
    pub brand: BrandSlug,
    pub av_transport_url: Option<String>,
    pub rendering_control_url: Option<String>,
}

fn build_msearch_packet(host: &str, st: &str, mx: u8) -> Vec<u8> {
    format!(
        "M-SEARCH * HTTP/1.1\r\n\
         HOST: {host}\r\n\
         MAN: \"ssdp:discover\"\r\n\
         MX: {mx}\r\n\
         ST: {st}\r\n\
         USER-AGENT: HeyoSync/1.0 UPnP/1.1\r\n\r\n"
    )
    .into_bytes()
}

/// 解析 SSDP 响应报文中的指定 HTTP 头（大小写不敏感）
fn extract_header(raw: &str, key: &str) -> Option<String> {
    let key_lower = key.to_ascii_lowercase();
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().to_ascii_lowercase() == key_lower {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// 校验并提取 http(s)://ip[:port]/... 中的纯 IPv4 主机地址，拒绝 userinfo 与域名防 SSRF
fn extract_http_host_ip(url: &str) -> Option<Ipv4Addr> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next()?;
    host.parse::<Ipv4Addr>().ok()
}

/// 将相对控制路径与 LOCATION / URLBase 拼接为完整控制 URL
pub fn resolve_control_url(base_url: &str, control_path: &str) -> String {
    let trimmed = control_path.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    // 提取 scheme://host:port
    let origin = if let Some(scheme_end) = base_url.find("://") {
        let rest = &base_url[scheme_end + 3..];
        let path_start = rest
            .find('/')
            .map(|i| scheme_end + 3 + i)
            .unwrap_or(base_url.len());
        &base_url[..path_start]
    } else {
        base_url
    };

    if trimmed.starts_with('/') {
        format!("{origin}{trimmed}")
    } else if base_url.len() > origin.len() {
        let path_part = &base_url[origin.len()..];
        let sub_dir = path_part.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        format!("{origin}{sub_dir}/{trimmed}")
    } else {
        format!("{origin}/{trimmed}")
    }
}

#[derive(Default)]
struct ParsedDeviceNode {
    friendly_name: String,
    manufacturer: String,
    model_name: String,
    udn: Option<String>,
    av_transport_path: Option<String>,
    rendering_control_path: Option<String>,
}

/// 解析 UPnP MediaRenderer deviceDescription.xml
///
/// 工程保障：
/// 1. 先收集服务相对路径、待完整扫描后再统一结合 `<URLBase>` 拼接（兼容 `<URLBase>` 位于 `</device>` 之后的小米/老电视 XML）；
/// 2. 支持 `Event::CData` 与分段 `Event::Text` 累加，避免 `&amp;` 或注释导致字段被截断；
/// 3. 按 `<device>` 栈隔离嵌套子设备，优先选取含 `AVTransport` 的节点并向父设备补全友好名/品牌。
pub fn parse_device_description_xml(
    ip: Ipv4Addr,
    location: &str,
    xml: &str,
) -> Option<DlnaDiscoveredDevice> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut device_stack: Vec<ParsedDeviceNode> = Vec::new();
    let mut matched_node: Option<ParsedDeviceNode> = None;

    let mut current_tag = String::new();
    let mut text_buf = String::new();
    let mut in_service = false;
    let mut url_base: Option<String> = None;

    let mut cur_svc_type = String::new();
    let mut cur_ctrl_url = String::new();

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if name == "device" {
                    device_stack.push(ParsedDeviceNode::default());
                } else if name == "service" {
                    in_service = true;
                    cur_svc_type.clear();
                    cur_ctrl_url.clear();
                }
                current_tag = name;
                text_buf.clear();
            }
            Ok(Event::Text(e)) => {
                if let Ok(unescaped) = e.unescape() {
                    text_buf.push_str(&unescaped);
                }
            }
            Ok(Event::CData(e)) => {
                text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                let value = text_buf.trim();

                if !value.is_empty() && name == current_tag {
                    if in_service {
                        match name.as_str() {
                            "servicetype" => cur_svc_type = value.to_string(),
                            "controlurl" => cur_ctrl_url = value.to_string(),
                            _ => {}
                        }
                    } else if name == "urlbase" && url_base.is_none() {
                        url_base = Some(value.to_string());
                    } else if let Some(dev) = device_stack.last_mut() {
                        match name.as_str() {
                            "friendlyname" if dev.friendly_name.is_empty() => {
                                dev.friendly_name = value.to_string();
                            }
                            "manufacturer" if dev.manufacturer.is_empty() => {
                                dev.manufacturer = value.to_string();
                            }
                            "modelname" if dev.model_name.is_empty() => {
                                dev.model_name = value.to_string();
                            }
                            "udn" if dev.udn.is_none() => {
                                dev.udn = Some(value.to_string());
                            }
                            _ => {}
                        }
                    }
                }

                if name == "service" && in_service {
                    if let Some(dev) = device_stack.last_mut() {
                        let st_lower = cur_svc_type.to_ascii_lowercase();
                        if st_lower.contains("avtransport")
                            && !cur_ctrl_url.is_empty()
                            && dev.av_transport_path.is_none()
                        {
                            dev.av_transport_path = Some(cur_ctrl_url.clone());
                        } else if st_lower.contains("renderingcontrol")
                            && !cur_ctrl_url.is_empty()
                            && dev.rendering_control_path.is_none()
                        {
                            dev.rendering_control_path = Some(cur_ctrl_url.clone());
                        }
                    }
                    in_service = false;
                } else if name == "device" {
                    if let Some(mut node) = device_stack.pop() {
                        if node.av_transport_path.is_some() && matched_node.is_none() {
                            // 子设备若缺少名称/厂商/UDN，从父设备逐层补全
                            for parent in device_stack.iter().rev() {
                                if node.friendly_name.is_empty() {
                                    node.friendly_name = parent.friendly_name.clone();
                                }
                                if node.manufacturer.is_empty() {
                                    node.manufacturer = parent.manufacturer.clone();
                                }
                                if node.model_name.is_empty() {
                                    node.model_name = parent.model_name.clone();
                                }
                                if node.udn.is_none() {
                                    node.udn = parent.udn.clone();
                                }
                            }
                            matched_node = Some(node);
                        }
                    }
                }

                current_tag.clear();
                text_buf.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let node = matched_node?;
    let av_path = node.av_transport_path?;
    let base = url_base
        .as_deref()
        .filter(|u| extract_http_host_ip(u) == Some(ip))
        .unwrap_or(location);

    let av_transport_url = Some(resolve_control_url(base, &av_path));
    let rendering_control_url = node
        .rendering_control_path
        .as_deref()
        .map(|p| resolve_control_url(base, p));

    let friendly_name = if node.friendly_name.is_empty() {
        format!("DLNA 电视 ({ip})")
    } else {
        node.friendly_name
    };
    let combined = format!("{} {} {}", node.manufacturer, node.model_name, friendly_name);
    let brand = match_brand(&combined);

    Some(DlnaDiscoveredDevice {
        ip,
        location: location.to_string(),
        udn: node.udn,
        friendly_name,
        manufacturer: node.manufacturer,
        model_name: node.model_name,
        brand,
        av_transport_url,
        rendering_control_url,
    })
}

fn build_http_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(XML_FETCH_TIMEOUT)
        .no_proxy()
        .build()
        .ok()
}

/// 安全拉取设备描述 XML（校验 host 与响应源 IP 一致、检查 2xx 状态码、限制体积 ≤ 256 KiB）
pub async fn fetch_device_description(
    client: &reqwest::Client,
    ip: Ipv4Addr,
    location: &str,
) -> Option<DlnaDiscoveredDevice> {
    if extract_http_host_ip(location) != Some(ip) {
        return None;
    }
    let mut resp = client.get(location).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len as usize > MAX_DESC_XML_BYTES)
    {
        return None;
    }

    let mut raw = Vec::with_capacity(4096);
    while let Ok(Some(chunk)) = resp.chunk().await {
        if raw.len().saturating_add(chunk.len()) > MAX_DESC_XML_BYTES {
            return None;
        }
        raw.extend_from_slice(&chunk);
    }
    let xml = String::from_utf8_lossy(&raw);
    parse_device_description_xml(ip, location, &xml)
}

fn device_richness_score(dev: &DlnaDiscoveredDevice) -> u8 {
    let mut s = 0u8;
    if dev.av_transport_url.is_some() {
        s += 4;
    }
    if dev.rendering_control_url.is_some() {
        s += 2;
    }
    if dev.udn.is_some() {
        s += 2;
    }
    if !dev.friendly_name.starts_with("DLNA 电视") {
        s += 1;
    }
    s
}

/// 在所有物理局域网网卡（及用户指定网卡）上并发执行 SSDP 扫描，并边收包边流式并发拉取解析 XML
pub async fn scan_ssdp_devices(
    timeout: Duration,
    preferred_lan_ip: Option<Ipv4Addr>,
) -> Vec<DlnaDiscoveredDevice> {
    let Some(client) = build_http_client() else {
        return Vec::new();
    };

    let ifaces = scan_bind_ips(preferred_lan_ip);
    let bind_ips = if ifaces.is_empty() {
        vec![Ipv4Addr::UNSPECIFIED]
    } else {
        ifaces
    };

    let (tx, mut rx) = mpsc::channel::<(String, Ipv4Addr)>(128);
    let mut udp_handles = Vec::with_capacity(bind_ips.len());

    for local_ip in bind_ips {
        let tx_clone = tx.clone();
        udp_handles.push(tokio::spawn(async move {
            discover_on_interface(local_ip, timeout, tx_clone).await;
        }));
    }
    drop(tx);

    // 流式去重：每收到一条新 LOCATION 立刻并发拉取 XML，无需等待整个 UDP 窗口结束
    let mut seen_locs = HashSet::new();
    let mut fetch_handles = Vec::new();
    while let Some((loc, ip)) = rx.recv().await {
        if !seen_locs.insert(loc.clone()) {
            continue;
        }
        let c = client.clone();
        fetch_handles.push(tokio::spawn(async move {
            fetch_device_description(&c, ip, &loc).await
        }));
    }

    for h in udp_handles {
        let _ = h.await;
    }

    let mut by_ip: HashMap<Ipv4Addr, DlnaDiscoveredDevice> = HashMap::new();
    for fh in fetch_handles {
        if let Ok(Some(dev)) = fh.await {
            match by_ip.get(&dev.ip) {
                Some(existing) if device_richness_score(existing) >= device_richness_score(&dev) => {}
                _ => {
                    by_ip.insert(dev.ip, dev);
                }
            }
        }
    }
    by_ip.into_values().collect()
}

/// 组播受限兜底：针对已知/手动添加的单台电视 IP 执行单播 SSDP 探测与缓存 LOCATION 复验
pub async fn probe_ssdp_unicast(
    ip: Ipv4Addr,
    cached_location: Option<&str>,
    timeout: Duration,
) -> Option<DlnaDiscoveredDevice> {
    let client = build_http_client()?;

    // 1. 若有上次记录的 LOCATION，优先直接单播 HTTP GET 复验（最快 5~50ms 命中）
    if let Some(loc) = cached_location {
        if let Some(dev) = fetch_device_description(&client, ip, loc).await {
            return Some(dev);
        }
    }

    // 2. 向目标 IP:1900 发送单播 M-SEARCH，穿透禁用组播的路由器
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    let _ = sock.set_reuse_address(true);
    let _ = sock.set_nonblocking(true);
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into())
        .ok()?;
    let std_udp: std::net::UdpSocket = sock.into();
    let udp = UdpSocket::from_std(std_udp).ok()?;

    let target = SocketAddr::V4(SocketAddrV4::new(ip, SSDP_PORT));
    let unicast_host = format!("{ip}:{SSDP_PORT}");
    for st in [
        "urn:schemas-upnp-org:device:MediaRenderer:1",
        "urn:schemas-upnp-org:service:AVTransport:1",
    ] {
        let pkt_std = build_msearch_packet("239.255.255.250:1900", st, 1);
        let _ = udp.send_to(&pkt_std, target).await;
        let pkt_uni = build_msearch_packet(&unicast_host, st, 1);
        let _ = udp.send_to(&pkt_uni, target).await;
    }

    let mut seen = HashSet::new();
    let mut buf = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, udp.recv_from(&mut buf)).await {
            Ok(Ok((n, SocketAddr::V4(src)))) if *src.ip() == ip => {
                let raw = String::from_utf8_lossy(&buf[..n]);
                if let Some(loc) = extract_header(&raw, "location") {
                    if seen.insert(loc.clone()) {
                        if let Some(dev) = fetch_device_description(&client, ip, &loc).await {
                            return Some(dev);
                        }
                    }
                }
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    None
}

async fn send_msearch_burst(udp: &UdpSocket, target: SocketAddr) {
    for st in [
        "urn:schemas-upnp-org:service:AVTransport:1",
        "urn:schemas-upnp-org:device:MediaRenderer:1",
    ] {
        let pkt = build_msearch_packet("239.255.255.250:1900", st, 1);
        let _ = udp.send_to(&pkt, target).await;
    }
}

async fn discover_on_interface(
    local_ip: Ipv4Addr,
    timeout: Duration,
    tx: mpsc::Sender<(String, Ipv4Addr)>,
) {
    let Ok(sock) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
        return;
    };
    let _ = sock.set_reuse_address(true);
    let _ = sock.set_nonblocking(true);
    if sock.bind(&SocketAddrV4::new(local_ip, 0).into()).is_err() {
        return;
    }
    if local_ip != Ipv4Addr::UNSPECIFIED {
        let _ = sock.set_multicast_if_v4(&local_ip);
    }
    let _ = sock.set_multicast_ttl_v4(2);

    let std_udp: std::net::UdpSocket = sock.into();
    let Ok(udp) = UdpSocket::from_std(std_udp) else {
        return;
    };

    let target = SocketAddr::V4(SocketAddrV4::new(SSDP_MULTICAST, SSDP_PORT));
    // 第 1 轮立刻发包，250ms 后补发第 2 轮抗 Wi-Fi 组播丢包（配合 MX: 1 在 1500ms 内完整回收）
    send_msearch_burst(&udp, target).await;

    let mut buf = [0u8; 4096];
    let started = tokio::time::Instant::now();
    let retry_at = started + Duration::from_millis(250);
    let deadline = started + timeout;
    let mut resent = false;

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let next_wait = if !resent && now < retry_at && retry_at < deadline {
            retry_at.saturating_duration_since(now)
        } else {
            deadline.saturating_duration_since(now)
        };

        match tokio::time::timeout(next_wait, udp.recv_from(&mut buf)).await {
            Ok(Ok((n, SocketAddr::V4(src)))) => {
                let raw = String::from_utf8_lossy(&buf[..n]);
                if let Some(loc) = extract_header(&raw, "location") {
                    let _ = tx.send((loc, *src.ip())).await;
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
            Ok(Err(_)) => break,
            Err(_) => {
                if !resent && tokio::time::Instant::now() < deadline {
                    resent = true;
                    send_msearch_burst(&udp, target).await;
                } else {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typical_tv_upnp_description_and_resolves_relative_urls() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <root xmlns="urn:schemas-upnp-org:device-1-0">
          <device>
            <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
            <friendlyName>客厅 小米电视 S Pro 75</friendlyName>
            <manufacturer>Xiaomi</manufacturer>
            <modelName>MiTV-MSSP3</modelName>
            <UDN>uuid:12345678-abcd-ef00-1122-334455667788</UDN>
            <serviceList>
              <service>
                <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
                <controlURL>/upnp/control/AVTransport1</controlURL>
              </service>
              <service>
                <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
                <controlURL>control/RenderingControl1</controlURL>
              </service>
            </serviceList>
          </device>
        </root>"#;

        let dev = parse_device_description_xml(
            Ipv4Addr::new(192, 168, 1, 42),
            "http://192.168.1.42:49152/upnp/desc.xml",
            xml,
        )
        .expect("should parse valid MediaRenderer XML");

        assert_eq!(dev.brand, BrandSlug::Xiaomi);
        assert_eq!(dev.friendly_name, "客厅 小米电视 S Pro 75");
        assert_eq!(
            dev.av_transport_url.as_deref(),
            Some("http://192.168.1.42:49152/upnp/control/AVTransport1")
        );
        assert_eq!(
            dev.rendering_control_url.as_deref(),
            Some("http://192.168.1.42:49152/upnp/control/RenderingControl1")
        );
        // 验证无尾斜杠 URLBase 拼接相对路径绝不误切 scheme 中的双斜杠
        assert_eq!(
            resolve_control_url("http://192.168.1.42:49152", "control/AVTransport1"),
            "http://192.168.1.42:49152/control/AVTransport1"
        );
    }

    #[test]
    fn parses_trailing_urlbase_cdata_entities_and_nested_device() {
        let xml = r#"<?xml version="1.0"?>
        <root xmlns="urn:schemas-upnp-org:device-1-0">
          <device>
            <friendlyName><![CDATA[客厅 & 影音房 小米电视]]></friendlyName>
            <manufacturer>Xiaomi</manufacturer>
            <modelName>hyperDLNA</modelName>
            <UDN>uuid:17350280-0350-9600-0000-E037BFD97E6A</UDN>
            <serviceList>
              <service>
                <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
                <controlURL>render/avt_control</controlURL>
              </service>
            </serviceList>
          </device>
          <URLBase>http://192.168.5.27:49153/smartshare/</URLBase>
        </root>"#;

        let dev = parse_device_description_xml(
            Ipv4Addr::new(192, 168, 5, 27),
            "http://192.168.5.27:49152/description.xml",
            xml,
        )
        .expect("should honor trailing URLBase");

        assert_eq!(dev.friendly_name, "客厅 & 影音房 小米电视");
        assert_eq!(
            dev.udn.as_deref(),
            Some("uuid:17350280-0350-9600-0000-E037BFD97E6A")
        );
        assert_eq!(
            dev.av_transport_url.as_deref(),
            Some("http://192.168.5.27:49153/smartshare/render/avt_control")
        );
    }

    #[test]
    fn rejects_ssrf_location_host_mismatch() {
        assert_eq!(
            extract_http_host_ip("http://192.168.5.27:49152/description.xml"),
            Some(Ipv4Addr::new(192, 168, 5, 27))
        );
        assert_eq!(extract_http_host_ip("http://127.0.0.1:8080/a.xml"), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(extract_http_host_ip("http://evil.com/desc.xml"), None);
        assert_eq!(extract_http_host_ip("http://192.168.5.27@127.0.0.1/a.xml"), None);
        assert_eq!(extract_http_host_ip("file:///etc/passwd"), None);
    }
}
