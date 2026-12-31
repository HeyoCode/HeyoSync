//! 三级防“电脑失声”落盘与自愈保护（进程强杀重启自动还原 + 停投 RAII 还原 + 托盘一键急救）

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioRecoveryRecord {
    pub original_default_device_id: Option<String>,
    pub original_muted: bool,
    pub muted_physical_endpoint: bool,
    pub switched_default_device: bool,
    pub pid: u32,
}

/// 默认落盘路径：%LOCALAPPDATA%\HeyoSync\audio_recovery.json
pub fn default_recovery_path() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("HeyoSync").join("audio_recovery.json")
}

pub fn save_recovery_record(path: &Path, rec: &AudioRecoveryRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(rec).unwrap_or_default();
    std::fs::write(path, json)
}

pub fn load_recovery_record(path: &Path) -> Option<AudioRecoveryRecord> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn clear_recovery_record(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// 设置或取消系统默认物理播放设备的端点静音状态（返回更改前的原始静音状态）
#[cfg(windows)]
pub fn set_endpoint_mute(device_id: Option<&str>, mute: bool) -> Result<bool, String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("创建 MMDeviceEnumerator 失败: {e}"))?;

        let device = if let Some(id) = device_id {
            let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            enumerator
                .GetDevice(PCWSTR(wide.as_ptr()))
                .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
                .map_err(|e| format!("定位播放设备失败: {e}"))?
        } else {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("未检测到默认物理播放设备: {e}"))?
        };

        let _unused: Option<PWSTR> = None;
        let vol: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("激活 IAudioEndpointVolume 失败: {e}"))?;

        let prev_muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        vol.SetMute(mute, std::ptr::null())
            .map_err(|e| format!("设置物理端点静音({mute})失败: {e}"))?;
        Ok(prev_muted)
    }
}

#[cfg(not(windows))]
pub fn set_endpoint_mute(_device_id: Option<&str>, _mute: bool) -> Result<bool, String> {
    Ok(false)
}

/// 进程启动自愈：检测上次异常崩溃/强杀留下的 audio_recovery.json，立即还原设备并清理
pub fn recover_if_dirty() -> bool {
    let path = default_recovery_path();
    let Some(rec) = load_recovery_record(&path) else {
        return false;
    };
    tracing::warn!(
        "检测到上次异常退出遗留的音频恢复记录（原 PID {}），正在自动还原电脑扬声器...",
        rec.pid
    );
    apply_restore(&rec);
    clear_recovery_record(&path);
    true
}

/// 托盘右键/底栏“恢复电脑默认声音”手动急救入口：有落盘先按原值还原，否则强制取消当前默认设备静音
pub fn force_recover_system_audio() -> Result<String, String> {
    let path = default_recovery_path();
    if let Some(rec) = load_recovery_record(&path) {
        apply_restore(&rec);
        clear_recovery_record(&path);
        return Ok("已按保护快照还原默认输出设备并恢复声音".to_string());
    }
    match set_endpoint_mute(None, false) {
        Ok(_) => Ok("已确认并取消默认扬声器静音".to_string()),
        Err(e) => Err(e),
    }
}

pub fn apply_restore(rec: &AudioRecoveryRecord) {
    if rec.switched_default_device {
        if let Some(ref orig_id) = rec.original_default_device_id {
            if let Err(e) = crate::audio_virtual::set_global_default_playback_device(orig_id) {
                tracing::error!("还原原默认播放设备失败: {e}");
            }
        }
    }
    if rec.muted_physical_endpoint {
        if let Err(e) = set_endpoint_mute(rec.original_default_device_id.as_deref(), rec.original_muted) {
            tracing::error!("还原物理扬声器静音状态失败: {e}");
        }
    }
}

/// RAII 音频守护句柄：离开作用域（停投 / 切源 / 正常退出）自动执行恢复并删除落盘锁文件
pub struct AudioGuardHandle {
    path: PathBuf,
    record: AudioRecoveryRecord,
    restored: bool,
}

impl AudioGuardHandle {
    pub fn arm(record: AudioRecoveryRecord) -> Self {
        let path = default_recovery_path();
        if let Err(e) = save_recovery_record(&path, &record) {
            tracing::warn!("写入音频防失声落盘记录失败: {e}");
        }
        Self {
            path,
            record,
            restored: false,
        }
    }

    pub fn restore_now(&mut self) {
        if !self.restored {
            apply_restore(&self.record);
            clear_recovery_record(&self.path);
            self.restored = true;
        }
    }
}

impl Drop for AudioGuardHandle {
    fn drop(&mut self) {
        self.restore_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_record_persists_loads_and_clears_cleanly() {
        let tmp = std::env::temp_dir().join(format!(
            "heyosync_audio_guard_test_{}.json",
            std::process::id()
        ));
        let rec = AudioRecoveryRecord {
            original_default_device_id: Some("{0.0.0.00000000}.{test-guid}".to_string()),
            original_muted: false,
            muted_physical_endpoint: true,
            switched_default_device: false,
            pid: std::process::id(),
        };
        save_recovery_record(&tmp, &rec).expect("save recovery");
        let loaded = load_recovery_record(&tmp).expect("load recovery");
        assert_eq!(loaded, rec);
        clear_recovery_record(&tmp);
        assert!(load_recovery_record(&tmp).is_none());
    }
}
