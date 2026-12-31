//! 物理局域网网卡枚举与多虚拟网卡（WSL / Hyper-V / Docker / VMware / VPN TUN）智能过滤

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};

const VIRTUAL_KEYWORDS: &[&str] = &[
    "vethernet",
    "wsl",
    "hyper-v",
    "docker",
    "vmware",
    "vmnet",
    "virtualbox",
    "vbox",
    "zerotier",
    "tailscale",
    "clash",
    "mihomo",
    "wintun",
    "wireguard",
    "tun",
    "tap",
    "vpn",
    "loopback",
    "teredo",
    "bluetooth",
    "oray",
    "radmin",
    "hamachi",
    "npcap",
    "virtual",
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

/// 判断网卡名或地址是否属于虚拟适配器 / VPN / 链路本地地址
pub fn is_virtual_interface(name: &str, ip: Ipv4Addr) -> bool {
    let lower = name.to_ascii_lowercase();
    if VIRTUAL_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }
    let oct = ip.octets();
    // 169.254.0.0/16 APIPA 链路本地；100.64.0.0/10 常见 VPN/Tailscale CGNAT；198.18.0.0/15 Clash Fake-IP
    if (oct[0] == 169 && oct[1] == 254)
        || (oct[0] == 100 && (oct[1] & 0xC0) == 64)
        || (oct[0] == 198 && (oct[1] & 0xFE) == 18)
    {
        return true;
    }
    false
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

/// 为候选局域网网卡打分（越高越优先）
fn score_interface(name: &str, ip: Ipv4Addr, is_virtual: bool, is_wired: bool) -> i32 {
    let mut s = 0;
    if is_virtual {
        s -= 1000;
    } else {
        s += 500;
    }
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

/// 枚举本机所有非回环 IPv4 接口，按物理局域网优先级降序返回
pub fn list_lan_interfaces() -> Vec<LocalInterface> {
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

    list.sort_by(|a, b| b.score.cmp(&a.score));
    list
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
    if let Some(best_phys) = ifaces.iter().filter(|i| !i.is_virtual).max_by_key(|i| i.score) {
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

    fn mk(name: &str, ip: [u8; 4], mask: [u8; 4]) -> LocalInterface {
        let addr = Ipv4Addr::from(ip);
        let virt = is_virtual_interface(name, addr);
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
    fn filters_wsl_vmware_clash_and_picks_matching_physical_nic() {
        let ifaces = vec![
            mk("vEthernet (WSL)", [172, 25, 144, 1], [255, 255, 240, 0]),
            mk("VMware Network Adapter VMnet8", [192, 168, 128, 1], [255, 255, 255, 0]),
            mk("Clash Meta TUN", [198, 18, 0, 1], [255, 255, 0, 0]),
            mk("WLAN", [192, 168, 50, 22], [255, 255, 255, 0]),
            mk("以太网", [192, 168, 1, 10], [255, 255, 255, 0]),
        ];

        assert!(ifaces[0].is_virtual);
        assert!(ifaces[1].is_virtual);
        assert!(ifaces[2].is_virtual);
        assert!(!ifaces[4].is_virtual);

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
}
