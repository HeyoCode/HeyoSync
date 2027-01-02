//! 物理局域网网卡枚举与多虚拟网卡（WSL / Hyper-V / Docker / VMware / VPN / 加速器 TAP）智能过滤

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};

const VIRTUAL_KEYWORDS: &[&str] = &[
    "vethernet",
    "wsl",
    "hyper-v",
    "hyperv",
    "docker",
    "podman",
    "vmware",
    "vmnet",
    "virtualbox",
    "vbox",
    "zerotier",
    "tailscale",
    "clash",
    "mihomo",
    "sing-box",
    "nekobox",
    "v2ray",
    "wintun",
    "wireguard",
    "openvpn",
    "nordlynx",
    "mullvad",
    "warp",
    "softether",
    "easytier",
    "utun",
    "tun",
    "tap",
    "vpn",
    "loopback",
    "teredo",
    "bluetooth",
    "蓝牙",
    "虚拟",
    "oray",
    "sunlogin",
    "向日葵",
    "蒲公英",
    "radmin",
    "hamachi",
    "npcap",
    "virtual",
    "km-test",
    "netease uu",
    "uu加速器",
    "leigod",
    "雷神",
    "cpolar",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalInterface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub is_virtual: bool,
    pub is_wired_hint: bool,
    pub score: i32,
}

/// 判断网卡名（或适配器描述）及地址是否属于虚拟适配器 / VPN / 加速器 / 链路本地地址
pub fn is_virtual_interface(name: &str, ip: Ipv4Addr) -> bool {
    is_virtual_interface_with_desc(name, "", ip)
}

/// 同时基于友好名与驱动描述判断虚拟适配器（可识别伪装成「以太网 2」的 TAP/加速器/虚拟驱动）
pub fn is_virtual_interface_with_desc(name: &str, description: &str, ip: Ipv4Addr) -> bool {
    let lower_name = name.to_ascii_lowercase();
    let lower_desc = description.to_ascii_lowercase();
    if VIRTUAL_KEYWORDS
        .iter()
        .any(|kw| lower_name.contains(kw) || lower_desc.contains(kw))
    {
        return true;
    }
    let oct = ip.octets();
    // 169.254.0.0/16 APIPA 链路本地；100.64.0.0/10 常见 VPN/Tailscale CGNAT；198.18.0.0/15 Clash Fake-IP
    (oct[0] == 169 && oct[1] == 254)
        || (oct[0] == 100 && (oct[1] & 0xC0) == 64)
        || (oct[0] == 198 && (oct[1] & 0xFE) == 18)
}

/// 判断是否更可能是有线以太网网卡（显式排除含 wlan/wi-fi 的无线接口）
fn is_wired_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("wlan")
        || lower.contains("wi-fi")
        || lower.contains("wifi")
        || lower.contains("wireless")
        || lower.contains("无线")
    {
        return false;
    }
    lower.contains("ethernet")
        || lower.contains("以太网")
        || lower.contains("gbe")
        || lower.contains("eth")
        || lower.contains("local area")
        || lower == "lan"
        || lower.starts_with("lan ")
        || lower.ends_with(" lan")
}

/// 判断两个 IPv4 地址在给定子网掩码下是否同子网
pub fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, mask: Ipv4Addr) -> bool {
    let m = u32::from(mask);
    (u32::from(a) & m) == (u32::from(b) & m)
}

/// 将 CIDR 前缀长度转换为 IPv4 子网掩码
fn prefix_len_to_netmask(prefix_len: u8) -> Ipv4Addr {
    if prefix_len == 0 {
        Ipv4Addr::new(0, 0, 0, 0)
    } else if prefix_len >= 32 {
        Ipv4Addr::new(255, 255, 255, 255)
    } else {
        let mask = !0u32 << (32 - prefix_len);
        Ipv4Addr::from(mask)
    }
}

/// 为候选局域网网卡打分（越高越优先）
fn score_interface(name: &str, ip: Ipv4Addr, is_virtual: bool, is_wired: bool) -> i32 {
    let mut s = if is_virtual { -1000 } else { 500 };
    if is_wired {
        s += 120;
    }
    let oct = ip.octets();
    // 家庭与办公私有网段优先：192.168.x.x > 10.x.x.x > 172.16-31.x.x（172.x 常见于 WSL/Docker）
    if oct[0] == 192 && oct[1] == 168 {
        s += 80;
    } else if oct[0] == 10 {
        s += 50;
    } else if oct[0] == 172 && (16..=31).contains(&oct[1]) {
        s += 20;
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("wi-fi") || lower.contains("wlan") || lower.contains("无线") {
        s += 60;
    }
    s
}

/// Windows 原生枚举：仅保留 OperStatus == Up 的活跃网卡，并联合 FriendlyName + Description + IfType 精确判定虚拟与有线网卡
#[cfg(windows)]
fn list_lan_interfaces_windows() -> Option<Vec<LocalInterface>> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
        IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    unsafe fn pwstr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 16 * 1024;
    let mut buf: Vec<u8> = vec![0u8; buf_len as usize];

    for _ in 0..4 {
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null_mut(),
                buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut buf_len,
            )
        };
        if ret == ERROR_SUCCESS {
            break;
        } else if ret == ERROR_BUFFER_OVERFLOW && buf_len > 0 {
            buf.resize(buf_len as usize, 0);
        } else {
            return None;
        }
    }

    let mut list = Vec::new();
    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;

    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        cur = adapter.Next;

        // 跳过已断开/未启用/回环适配器，彻底消除断开的 TAP/蓝牙 169.254 幽灵网卡
        if adapter.OperStatus != IfOperStatusUp || adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
            continue;
        }

        let friendly = unsafe { pwstr_to_string(adapter.FriendlyName) };
        let desc = unsafe { pwstr_to_string(adapter.Description) };
        let display_name = if friendly.is_empty() {
            desc.clone()
        } else {
            friendly.clone()
        };
        let is_tunnel = adapter.IfType == IF_TYPE_TUNNEL;
        let has_gateway = !adapter.FirstGatewayAddress.is_null();

        let mut ua = adapter.FirstUnicastAddress;
        while !ua.is_null() {
            let unicast = unsafe { &*ua };
            ua = unicast.Next;

            let sa = unicast.Address.lpSockaddr;
            if sa.is_null() {
                continue;
            }
            let family = unsafe { (*sa).sa_family };
            if family != AF_INET {
                continue;
            }
            let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
            let ip_u32 = u32::from_be(unsafe { sin.sin_addr.S_un.S_addr });
            let ip = Ipv4Addr::from(ip_u32);
            if ip.is_loopback() || ip.is_unspecified() {
                continue;
            }

            let netmask = if unicast.OnLinkPrefixLength > 0 && unicast.OnLinkPrefixLength <= 32 {
                prefix_len_to_netmask(unicast.OnLinkPrefixLength)
            } else {
                Ipv4Addr::new(255, 255, 255, 0)
            };

            let is_virtual =
                is_tunnel || is_virtual_interface_with_desc(&display_name, &desc, ip);
            let is_wired_hint = if is_virtual || adapter.IfType == IF_TYPE_IEEE80211 {
                false
            } else if adapter.IfType == IF_TYPE_ETHERNET_CSMACD {
                !display_name.to_ascii_lowercase().contains("wi-fi")
                    && !display_name.to_ascii_lowercase().contains("wlan")
                    && !desc.to_ascii_lowercase().contains("wireless")
                    && !desc.to_ascii_lowercase().contains("wi-fi")
            } else {
                is_wired_name(&display_name)
            };

            let mut score = score_interface(&display_name, ip, is_virtual, is_wired_hint);
            if !is_virtual && has_gateway {
                // 具备默认网关的活跃物理局域网网卡加权优先于孤立网卡
                score += 40;
            }

            list.push(LocalInterface {
                name: display_name.clone(),
                ip,
                netmask,
                is_virtual,
                is_wired_hint,
                score,
            });
        }
    }

    list.sort_by_key(|a| std::cmp::Reverse(a.score));
    Some(list)
}

/// 跨平台兜底实现（非 Windows 或原生 API 异常时使用）
fn list_lan_interfaces_fallback() -> Vec<LocalInterface> {
    let Ok(addrs) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };

    let mut list: Vec<LocalInterface> = addrs
        .into_iter()
        .filter_map(|iface| {
            if iface.is_loopback() {
                return None;
            }
            let IpAddr::V4(ip) = iface.ip() else {
                return None;
            };
            if ip.is_loopback() || ip.is_unspecified() {
                return None;
            }
            let netmask = match iface.addr {
                if_addrs::IfAddr::V4(v4) => v4.netmask,
                _ => Ipv4Addr::new(255, 255, 255, 0),
            };
            let is_virtual = is_virtual_interface(&iface.name, ip);
            let is_wired_hint = !is_virtual && is_wired_name(&iface.name);
            let score = score_interface(&iface.name, ip, is_virtual, is_wired_hint);
            Some(LocalInterface {
                name: iface.name,
                ip,
                netmask,
                is_virtual,
                is_wired_hint,
                score,
            })
        })
        .collect();

    list.sort_by_key(|a| std::cmp::Reverse(a.score));
    list
}

/// 枚举本机所有活跃的非回环 IPv4 接口，按物理局域网优先级降序返回
pub fn list_lan_interfaces() -> Vec<LocalInterface> {
    #[cfg(windows)]
    {
        if let Some(list) = list_lan_interfaces_windows() {
            if !list.is_empty() {
                return list;
            }
        }
    }
    list_lan_interfaces_fallback()
}

/// 返回用于局域网广播/组播扫描的物理网卡 IP 列表（若用户手动指定了某张活跃网卡也纳入）
pub fn scan_bind_ips(preferred: Option<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let ifaces = list_lan_interfaces();
    let mut ips: Vec<Ipv4Addr> = ifaces
        .iter()
        .filter(|i| !i.is_virtual)
        .map(|i| i.ip)
        .collect();
    if let Some(pref) = preferred {
        if ifaces.iter().any(|i| i.ip == pref) && !ips.contains(&pref) {
            ips.insert(0, pref);
        }
    }
    ips
}

/// 从给定候选网卡中为指定目标电视 IP 择优挑选出向物理局域网 IP
pub fn select_best_ip_from(
    ifaces: &[LocalInterface],
    target: Option<Ipv4Addr>,
    preferred: Option<Ipv4Addr>,
) -> Option<Ipv4Addr> {
    if let Some(pref) = preferred {
        if ifaces.iter().any(|i| i.ip == pref) {
            return Some(pref);
        }
    }
    // 1. 优先精确匹配目标电视同子网的物理网卡
    if let Some(t) = target {
        if let Some(matched) = ifaces
            .iter()
            .filter(|i| !i.is_virtual && same_subnet(i.ip, t, i.netmask))
            .max_by_key(|i| i.score)
        {
            return Some(matched.ip);
        }
    }
    // 2. 其次选择得分最高的非虚拟物理网卡
    if let Some(best_phys) = ifaces
        .iter()
        .filter(|i| !i.is_virtual)
        .max_by_key(|i| i.score)
    {
        return Some(best_phys.ip);
    }
    // 3. 兜底返回任意最高分接口
    ifaces.iter().max_by_key(|i| i.score).map(|i| i.ip)
}

/// 便捷方法：直接读取本机网卡并为目标电视择优返回局域网 IP
pub fn pick_lan_ip_for_target(
    target: Option<Ipv4Addr>,
    preferred: Option<Ipv4Addr>,
) -> Option<Ipv4Addr> {
    let ifaces = list_lan_interfaces();
    select_best_ip_from(&ifaces, target, preferred)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(name: &str, desc: &str, ip: [u8; 4], mask: [u8; 4]) -> LocalInterface {
        let addr = Ipv4Addr::from(ip);
        let virt = is_virtual_interface_with_desc(name, desc, addr);
        let wired = !virt && is_wired_name(name);
        LocalInterface {
            name: name.into(),
            ip: addr,
            netmask: Ipv4Addr::from(mask),
            is_virtual: virt,
            is_wired_hint: wired,
            score: score_interface(name, addr, virt, wired),
        }
    }

    #[test]
    fn filters_wsl_vmware_clash_uu_bluetooth_and_picks_matching_physical_nic() {
        let ifaces = vec![
            mk("vEthernet (WSL)", "Hyper-V Virtual Ethernet Adapter", [172, 25, 144, 1], [255, 255, 240, 0]),
            mk("VMware Network Adapter VMnet8", "VMware Virtual Ethernet Adapter", [192, 168, 128, 1], [255, 255, 255, 0]),
            mk("Clash Meta TUN", "Wintun Userspace Tunnel", [198, 18, 0, 1], [255, 255, 0, 0]),
            mk("以太网 2", "Netease UU TAP-Win32 Adapter V9.21", [10, 88, 0, 2], [255, 255, 255, 0]),
            mk("蓝牙网络连接 2", "Bluetooth Device (Personal Area Network)", [192, 168, 44, 5], [255, 255, 255, 0]),
            mk("WLAN", "Intel Wi-Fi 6E AX211", [192, 168, 50, 22], [255, 255, 255, 0]),
            mk("以太网", "Intel(R) Ethernet Connection I219-V", [192, 168, 1, 10], [255, 255, 255, 0]),
        ];

        assert!(ifaces[0].is_virtual);
        assert!(ifaces[1].is_virtual);
        assert!(ifaces[2].is_virtual);
        assert!(ifaces[3].is_virtual, "伪装成以太网 2 的网易 UU TAP 驱动必须识别为虚拟网卡");
        assert!(ifaces[4].is_virtual, "中文蓝牙网络连接必须识别为虚拟网卡");
        assert!(!ifaces[5].is_virtual);
        assert!(!ifaces[6].is_virtual);

        // 无指定目标时，物理有线以太网优先
        assert_eq!(
            select_best_ip_from(&ifaces, None, None),
            Some(Ipv4Addr::new(192, 168, 1, 10))
        );
        // 目标在 WLAN 子网时，自动切至同子网物理 WLAN
        assert_eq!(
            select_best_ip_from(&ifaces, Some(Ipv4Addr::new(192, 168, 50, 88)), None),
            Some(Ipv4Addr::new(192, 168, 50, 22))
        );
        // 用户手动锁定网卡优先
        assert_eq!(
            select_best_ip_from(&ifaces, None, Some(Ipv4Addr::new(192, 168, 50, 22))),
            Some(Ipv4Addr::new(192, 168, 50, 22))
        );
    }

    #[test]
    fn converts_prefix_length_to_netmask_accurately() {
        assert_eq!(prefix_len_to_netmask(24), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!(prefix_len_to_netmask(20), Ipv4Addr::new(255, 255, 240, 0));
        assert_eq!(prefix_len_to_netmask(16), Ipv4Addr::new(255, 255, 0, 0));
        assert_eq!(prefix_len_to_netmask(0), Ipv4Addr::new(0, 0, 0, 0));
        assert_eq!(prefix_len_to_netmask(32), Ipv4Addr::new(255, 255, 255, 255));
    }
}
