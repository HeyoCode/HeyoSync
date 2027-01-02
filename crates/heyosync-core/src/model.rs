use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

/// 电视品牌标准标识（与前端离线精简 SVG 品牌库一一对应）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum BrandSlug {
    Xiaomi,
    Sony,
    Hisense,
    Lg,
    Tcl,
    Samsung,
    Skyworth,
    Huawei,
    Honor,
    Philips,
    Panasonic,
    Toshiba,
    Sharp,
    Konka,
    Changhong,
    Xgimi,
    Dangbei,
    GoogleTv,
    AppleTv,
    #[default]
    Generic,
}

/// 局域网电视统一能力画像（合并去重 SSDP / mDNS / UDP 信标 / ADB）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TvDevice {
    pub id: String,
    pub name: String,
    pub ip: Ipv4Addr,
    pub brand: BrandSlug,
    pub link_hint: String,
    /// 最近一次扫描或定向探测中是否确认局域网在线可达
    #[serde(default)]
    pub online: bool,
    /// UPnP 设备唯一标识（用于同一台电视 DHCP 换 IP 后自动合并去重）
    #[serde(default)]
    pub udn: Option<String>,
    /// 最近一次发现的 DLNA deviceDescription.xml 地址（用于组播受限时定向复验）
    #[serde(default)]
    pub dlna_location: Option<String>,
    pub has_tv_app: bool,
    pub app_online: bool,
    pub app_version: Option<String>,
    pub adb_legacy_port: Option<u16>,
    pub adb_tls_pair: Option<u16>,
    pub adb_tls_conn: Option<u16>,
    pub adb_authorized: bool,
    pub dlna_av_transport: Option<String>,
    pub dlna_rendering_ctrl: Option<String>,
    pub pinned: bool,
}

/// 实时投屏音频三态路由
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AudioRouteMode {
    #[default]
    TvOnly,
    Both,
    PcOnly,
}

/// 场景化画质预设
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum QualityPreset {
    #[default]
    Presentation,
    Cinema,
    LowBandwidth,
}

/// 当前投屏会话模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CastMode {
    #[default]
    Idle,
    ScreenLive,
    MediaDirect,
    WebReceiver,
}

/// 托盘销毁重建 WebView2 后瞬时水合用的完整状态快照
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStateSnapshot {
    pub version: String,
    pub host_lan_ip: Option<String>,
    pub firewall_allowed: bool,
    pub devices: Vec<TvDevice>,
    pub selected_device_id: Option<String>,
    pub cast_mode: CastMode,
    pub privacy_masked: bool,
    pub audio_mode: AudioRouteMode,
    pub isolate_app_audio: bool,
    pub quality: QualityPreset,
    pub latency_ms: Option<u32>,
    pub bitrate_mbps: Option<f32>,
    pub fps: Option<u32>,
    pub audio_healthy: bool,
    pub active_source_title: Option<String>,
    pub encoder_name: Option<String>,
    pub audio_route_detail: Option<String>,
    pub web_receiver_url: Option<String>,
    pub web_viewers: u32,
}

impl Default for AppStateSnapshot {
    fn default() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            host_lan_ip: None,
            firewall_allowed: true,
            devices: Vec::new(),
            selected_device_id: None,
            cast_mode: CastMode::Idle,
            privacy_masked: false,
            audio_mode: AudioRouteMode::TvOnly,
            isolate_app_audio: true,
            quality: QualityPreset::Presentation,
            latency_ms: None,
            bitrate_mbps: None,
            fps: None,
            audio_healthy: true,
            active_source_title: None,
            encoder_name: None,
            audio_route_detail: None,
            web_receiver_url: None,
            web_viewers: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_roundtrip_json() {
        let snap = AppStateSnapshot::default();
        let json = serde_json::to_string(&snap).expect("serialize snapshot");
        let back: AppStateSnapshot = serde_json::from_str(&json).expect("deserialize snapshot");
        assert_eq!(back.cast_mode, CastMode::Idle);
        assert_eq!(back.audio_mode, AudioRouteMode::TvOnly);
        assert!(back.isolate_app_audio);
    }
}
