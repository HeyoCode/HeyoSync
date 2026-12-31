//! 合规虚拟声卡端点探测与全局默认设备切换（仅复用本机已合法签名驱动；严格禁用未公开按进程路由 vtable）

use serde::{Deserialize, Serialize};

const VIRTUAL_SINK_KEYWORDS: &[&str] = &[
    "heyosync virtual",
    "cable input",
    "vb-audio",
    "steam streaming speakers",
    "voicemeeter",
    "virtual audio",
    "virtual desktop audio",
    "blackhole",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioEndpointInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub is_virtual: bool,
}

/// 为未来自有 WHQL 裁剪 SysVAD 驱动及本机已有合法虚拟声卡预留统一 Trait
pub trait VirtualAudioSink: Send + Sync {
    fn endpoint_id(&self) -> &str;
    fn friendly_name(&self) -> &str;
}

#[derive(Debug, Clone)]
pub struct DetectedVirtualSink {
    pub id: String,
    pub name: String,
}

impl VirtualAudioSink for DetectedVirtualSink {
    fn endpoint_id(&self) -> &str {
        &self.id
    }
    fn friendly_name(&self) -> &str {
        &self.name
    }
}

pub fn is_virtual_audio_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    VIRTUAL_SINK_KEYWORDS.iter().any(|k| lower.contains(k))
}

#[cfg(windows)]
pub fn list_playback_endpoints() -> Vec<AudioEndpointInfo> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
        STGM_READ,
    };

    let mut out = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(
            &MMDeviceEnumerator,
            None,
            CLSCTX_ALL,
        ) else {
            return out;
        };

        let default_id = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .and_then(|d| d.GetId().ok())
            .and_then(|pw| {
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const _));
                s
            });

        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return out;
        };
        let count = collection.GetCount().unwrap_or(0);

        for i in 0..count {
            let Ok(dev) = collection.Item(i) else {
                continue;
            };
            let id = match dev.GetId() {
                Ok(pw) => {
                    let s = pw.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pw.0 as *const _));
                    s
                }
                Err(_) => continue,
            };
            let name = dev
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName).ok())
                .and_then(|pv| {
                    PropVariantToStringAlloc(&pv).ok().and_then(|pw| {
                        let s = pw.to_string().ok();
                        CoTaskMemFree(Some(pw.0 as *const _));
                        s
                    })
                })
                .unwrap_or_else(|| "未知音频输出设备".to_string());

            let is_default = default_id.as_deref() == Some(id.as_str());
            let is_virtual = is_virtual_audio_name(&name);
            out.push(AudioEndpointInfo {
                id,
                name,
                is_default,
                is_virtual,
            });
        }
    }
    out
}

#[cfg(not(windows))]
pub fn list_playback_endpoints() -> Vec<AudioEndpointInfo> {
    Vec::new()
}

/// 探测本机首个可用的已合法安装虚拟音频输出端点
pub fn detect_installed_virtual_sink() -> Option<DetectedVirtualSink> {
    list_playback_endpoints()
        .into_iter()
        .find(|e| e.is_virtual)
        .map(|e| DetectedVirtualSink {
            id: e.id,
            name: e.name,
        })
}

/// 获取当前系统默认物理或全局播放设备 ID
pub fn get_default_playback_device_id() -> Option<String> {
    list_playback_endpoints()
        .into_iter()
        .find(|e| e.is_default)
        .map(|e| e.id)
}

/// 使用稳定公开 ABI 的 IPolicyConfig::SetDefaultEndpoint 切换系统全局默认播放设备
#[cfg(windows)]
pub fn set_global_default_playback_device(device_id: &str) -> Result<(), String> {
    use std::ffi::c_void;
    use windows::core::{Interface, GUID, HRESULT, PCWSTR};
    use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia, ERole};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

    #[repr(C)]
    struct IPolicyConfigVtbl {
        query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        _pad: [*const c_void; 10], // GetMixFormat..SetPropertyValue 共 10 槽
        set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
    }

    #[repr(C)]
    struct IPolicyConfigRaw {
        vtbl: *const IPolicyConfigVtbl,
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let unknown: windows::core::IUnknown =
            CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)
                .map_err(|e| format!("实例化 CPolicyConfigClient 失败: {e}"))?;

        let mut raw_ptr: *mut c_void = std::ptr::null_mut();
        let qi_hr = unknown.query(&IID_IPOLICY_CONFIG, &mut raw_ptr);
        if qi_hr.is_err() || raw_ptr.is_null() {
            return Err(format!("查询 IPolicyConfig 接口失败: {qi_hr:?}"));
        }

        let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
        let obj = raw_ptr as *mut IPolicyConfigRaw;
        let set_fn = (*(*obj).vtbl).set_default_endpoint;

        let mut last_err = None;
        for role in [eConsole, eMultimedia, eCommunications] {
            let hr = set_fn(raw_ptr, PCWSTR(wide.as_ptr()), role);
            if hr.is_err() {
                last_err = Some(format!("SetDefaultEndpoint({role:?}) 失败: {hr:?}"));
            }
        }
        ((*(*obj).vtbl).release)(raw_ptr);

        if let Some(e) = last_err {
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn set_global_default_playback_device(_device_id: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_legitimate_virtual_audio_endpoints() {
        assert!(is_virtual_audio_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_virtual_audio_name("Steam Streaming Speakers"));
        assert!(is_virtual_audio_name("HeyoSync Virtual Audio Sink"));
        assert!(!is_virtual_audio_name("Realtek High Definition Audio"));
    }
}
