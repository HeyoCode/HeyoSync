//! 多虚拟网卡过滤与 SSDP / mDNS / ADB 局域网电视发现融合模块

pub mod brand_match;
pub mod mdns;
pub mod net_iface;
pub mod registry;
pub mod ssdp;

pub use brand_match::match_brand;
pub use net_iface::{list_lan_interfaces, pick_lan_ip_for_target, LocalInterface};
pub use registry::DeviceRegistry;
