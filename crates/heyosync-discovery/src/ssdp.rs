//! SSDP 局域网 DLNA / UPnP MediaRenderer 发现与设备描述 XML 解析

use crate::brand_match::match_brand;
use crate::net_iface::list_lan_interfaces;
use heyosync_core::BrandSlug;
use quick_xml::events::Event;
use quick_xml::Reader;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;

const SSDP_MULTICAST: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;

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

fn build_msearch_packet(st: &str) -> Vec<u8> {
    format!(
        "M-SEARCH * HTTP/1.1\r\n\
         HOST: 239.255.255.250:1900\r\n\
         MAN: \"ssdp:discover\"\r\n\
         MX: 2\r\n\
         ST: {st}\r\n\
         USER-AGENT: HeyoSync/1.0 UPnP/1.1\r\n\r\n"
    )
    .into_bytes()
}

/// 解析 SSDP 响应报文中的 LOCATION 头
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

/// 将相对控制路径与 LOCATION / URLBase 拼接为完整控制 URL
pub fn resolve_control_url(base_url: &str, control_path: &str) -> String {
    let trimmed = control_path.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    // 提取 scheme://host:port
    let origin = if let Some(scheme_end) = base_url.find("://") {
        let rest = &base_url[scheme_end + 3..];
        let path_start = rest.find('/').map(|i| scheme_end + 3 + i).unwrap_or(base_url.len());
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

/// 解析 UPnP MediaRenderer deviceDescription.xml
pub fn parse_device_description_xml(
    ip: Ipv4Addr,
    location: &str,
    xml: &str,
) -> Option<DlnaDiscoveredDevice> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut current_tag = String::new();
    let mut in_service = false;
    let mut url_base: Option<String> = None;
    let mut friendly_name = String::new();
    let mut manufacturer = String::new();
    let mut model_name = String::new();
    let mut udn: Option<String> = None;

    let mut cur_svc_type = String::new();
    let mut cur_ctrl_url = String::new();
    let mut av_transport_url: Option<String> = None;
    let mut rendering_control_url: Option<String> = None;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if name == "service" {
                    in_service = true;
                    cur_svc_type.clear();
                    cur_ctrl_url.clear();
                }
                current_tag = name;
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if name == "service" && in_service {
                    let base = url_base.as_deref().unwrap_or(location);
                    if cur_svc_type.to_ascii_lowercase().contains("avtransport") && !cur_ctrl_url.is_empty() {
                        av_transport_url = Some(resolve_control_url(base, &cur_ctrl_url));
                    } else if cur_svc_type.to_ascii_lowercase().contains("renderingcontrol") && !cur_ctrl_url.is_empty() {
                        rendering_control_url = Some(resolve_control_url(base, &cur_ctrl_url));
                    }
                    in_service = false;
                }
                current_tag.clear();
            }
            Ok(Event::Text(e)) => {
                let text = e.unescape().map(|s| s.into_owned()).unwrap_or_default();
                if text.is_empty() {
                    continue;
                }
                if in_service {
                    match current_tag.as_str() {
                        "servicetype" => cur_svc_type = text,
                        "controlurl" => cur_ctrl_url = text,
                        _ => {}
                    }
                } else {
                    match current_tag.as_str() {
                        "urlbase" if url_base.is_none() => url_base = Some(text),
                        "friendlyname" if friendly_name.is_empty() => friendly_name = text,
                        "manufacturer" if manufacturer.is_empty() => manufacturer = text,
                        "modelname" if model_name.is_empty() => model_name = text,
                        "udn" if udn.is_none() => udn = Some(text),
                        _ => {}
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    av_transport_url.as_ref()?;
    if friendly_name.is_empty() {
        friendly_name = format!("DLNA 电视 ({ip})");
    }
    let combined = format!("{manufacturer} {model_name} {friendly_name}");
    let brand = match_brand(&combined);

    Some(DlnaDiscoveredDevice {
        ip,
        location: location.to_string(),
        udn,
        friendly_name,
        manufacturer,
        model_name,
        brand,
        av_transport_url,
        rendering_control_url,
    })
}

/// 在所有非虚拟物理局域网网卡上并发执行 SSDP 扫描并解析 DLNA 电视能力
pub async fn scan_ssdp_devices(timeout: Duration) -> Vec<DlnaDiscoveredDevice> {
    let ifaces: Vec<Ipv4Addr> = list_lan_interfaces()
        .into_iter()
        .filter(|i| !i.is_virtual)
        .map(|i| i.ip)
        .collect();

    let bind_ips = if ifaces.is_empty() {
        vec![Ipv4Addr::UNSPECIFIED]
    } else {
        ifaces
    };

    let mut locations: HashMap<String, Ipv4Addr> = HashMap::new();
    let mut handles = Vec::new();

    for local_ip in bind_ips {
        handles.push(tokio::spawn(async move {
            discover_on_interface(local_ip, timeout).await
        }));
    }

    for h in handles {
        if let Ok(found) = h.await {
            for (loc, ip) in found {
                locations.entry(loc).or_insert(ip);
            }
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(2500))
        .no_proxy()
        .build()
        .ok();
    let Some(client) = client else {
        return Vec::new();
    };

    let mut fetch_handles = Vec::new();
    let mut seen_ips = HashSet::new();
    for (loc, ip) in locations {
        if !seen_ips.insert((ip, loc.clone())) {
            continue;
        }
        let c = client.clone();
        fetch_handles.push(tokio::spawn(async move {
            let resp = c.get(&loc).send().await.ok()?;
            let xml = resp.text().await.ok()?;
            parse_device_description_xml(ip, &loc, &xml)
        }));
    }

    let mut devices = Vec::new();
    for fh in fetch_handles {
        if let Ok(Some(dev)) = fh.await {
            devices.push(dev);
        }
    }
    devices
}

async fn discover_on_interface(local_ip: Ipv4Addr, timeout: Duration) -> Vec<(String, Ipv4Addr)> {
    let Ok(sock) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
        return Vec::new();
    };
    let _ = sock.set_reuse_address(true);
    let _ = sock.set_nonblocking(true);
    if sock.bind(&SocketAddrV4::new(local_ip, 0).into()).is_err() {
        return Vec::new();
    }
    if local_ip != Ipv4Addr::UNSPECIFIED {
        let _ = sock.set_multicast_if_v4(&local_ip);
    }
    let _ = sock.set_multicast_ttl_v4(2);

    let std_udp: std::net::UdpSocket = sock.into();
    let Ok(udp) = UdpSocket::from_std(std_udp) else {
        return Vec::new();
    };

    let target = SocketAddr::V4(SocketAddrV4::new(SSDP_MULTICAST, SSDP_PORT));
    for st in [
        "urn:schemas-upnp-org:service:AVTransport:1",
        "urn:schemas-upnp-org:device:MediaRenderer:1",
    ] {
        let pkt = build_msearch_packet(st);
        let _ = udp.send_to(&pkt, target).await;
    }

    let mut found = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, udp.recv_from(&mut buf)).await {
            Ok(Ok((n, SocketAddr::V4(src)))) => {
                let raw = String::from_utf8_lossy(&buf[..n]);
                if let Some(loc) = extract_header(&raw, "location") {
                    found.push((loc, *src.ip()));
                }
            }
            _ => break,
        }
    }
    found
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
}
