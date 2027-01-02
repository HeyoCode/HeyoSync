//! 多虚拟网卡过滤与 SSDP / mDNS / UDP 19839 信标 / ADB 局域网电视发现融合模块

pub mod beacon;
pub mod brand_match;
pub mod mdns;
pub mod net_iface;
pub mod registry;
pub mod ssdp;

pub use beacon::{BeaconDiscoveredDevice, UdpBeaconCache, UDP_BEACON_PORT};
pub use brand_match::match_brand;
pub use net_iface::{list_lan_interfaces, pick_lan_ip_for_target, scan_bind_ips, LocalInterface};
pub use registry::{
    execute_lan_scan, probe_manual_ip, validate_manual_tv_ip, DeviceRegistry, KnownScanTarget,
    ManualProbeOutcome, ScanOutcome,
};
