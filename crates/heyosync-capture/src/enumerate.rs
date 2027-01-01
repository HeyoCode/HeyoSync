//! 真实 Windows 多显示器（含 Win11 HDR 状态检测）与可见应用窗口枚举

use crate::source::{CaptureSourceInfo, CaptureSourceKind};

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::collections::HashMap;
    use std::mem::size_of;
    use windows::core::{Interface, BOOL};
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput6};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
    };

    const MONITORINFOF_PRIMARY: u32 = 1;

    /// 通过 DXGI Output6 探测每块物理显示器是否处于 Win11 HDR 广色域模式
    fn detect_hdr_monitors() -> HashMap<String, bool> {
        let mut map = HashMap::new();
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return map;
            };
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut out_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(out_idx) {
                    out_idx += 1;
                    if let Ok(out6) = output.cast::<IDXGIOutput6>() {
                        if let Ok(desc) = out6.GetDesc1() {
                            let len = desc
                                .DeviceName
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(desc.DeviceName.len());
                            let dev_name = String::from_utf16_lossy(&desc.DeviceName[..len]);
                            let is_hdr =
                                desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                            map.insert(dev_name, is_hdr);
                        }
                    }
                }
            }
        }
        map
    }

    struct MonitorCollector {
        items: Vec<(String, u32, u32, bool)>,
    }

    unsafe extern "system" fn enum_monitor_cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let col = &mut *(lparam.0 as *mut MonitorCollector);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info.monitorInfo).as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let w = (r.right - r.left).unsigned_abs();
            let h = (r.bottom - r.top).unsigned_abs();
            let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
            let len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..len]);
            col.items.push((name, w, h, is_primary));
        }
        BOOL(1)
    }

    struct WindowCollector {
        self_pid: u32,
        items: Vec<CaptureSourceInfo>,
    }

    unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let col = &mut *(lparam.0 as *mut WindowCollector);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }

        // 过滤 Win10/11 UWP 后台挂起或虚拟桌面隐藏（Cloaked）幽灵窗口
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }

        let title_len = GetWindowTextLengthW(hwnd);
        if title_len <= 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; (title_len + 1) as usize];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..copied as usize])
            .trim()
            .to_string();
        if title.is_empty()
            || title == "Program Manager"
            || title == "Windows Input Experience"
            || title == "Microsoft Text Input Application"
        {
            return BOOL(1);
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == col.self_pid {
            return BOOL(1);
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return BOOL(1);
        }
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        if w < 180 || h < 120 {
            return BOOL(1);
        }

        let hwnd_val = hwnd.0 as isize;
        col.items.push(CaptureSourceInfo {
            id: format!("win-{hwnd_val}"),
            kind: CaptureSourceKind::Window,
            title,
            subtitle: format!("{w}×{h} · 单窗口隐私模式"),
            width: w,
            height: h,
            is_primary: false,
            is_hdr: false,
            monitor_index: None,
            device_name: None,
            hwnd: Some(hwnd_val),
            pid: Some(pid),
        });
        BOOL(1)
    }

    pub fn list_capture_sources_impl() -> Vec<CaptureSourceInfo> {
        let hdr_map = detect_hdr_monitors();
        let mut mon_col = MonitorCollector { items: Vec::new() };
        unsafe {
            let _ = EnumDisplayMonitors(
                None,
                None,
                Some(enum_monitor_cb),
                LPARAM(&mut mon_col as *mut MonitorCollector as isize),
            );
        }

        let mut out = Vec::new();
        for (idx, (dev_name, w, h, is_primary)) in mon_col.items.into_iter().enumerate() {
            let is_hdr = *hdr_map.get(&dev_name).unwrap_or(&false);
            let title = if is_primary {
                format!("主显示器 {}", idx + 1)
            } else {
                format!("扩展显示器 {}", idx + 1)
            };
            let subtitle = if is_hdr {
                format!("{w}×{h} · HDR 自动校准")
            } else {
                format!("{w}×{h} · 整屏")
            };
            out.push(CaptureSourceInfo {
                id: format!("mon-{idx}"),
                kind: CaptureSourceKind::Monitor,
                title,
                subtitle,
                width: w,
                height: h,
                is_primary,
                is_hdr,
                monitor_index: Some(idx),
                device_name: Some(dev_name),
                hwnd: None,
                pid: None,
            });
        }
        // 主显示器排在最前面
        out.sort_by_key(|m| !m.is_primary);

        let mut win_col = WindowCollector {
            self_pid: std::process::id(),
            items: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_window_cb),
                LPARAM(&mut win_col as *mut WindowCollector as isize),
            );
        }
        // 最多展示前 12 个活跃应用窗口保持界面简洁
        out.extend(win_col.items.into_iter().take(12));
        out
    }
}

/// 枚举当前桌面全部可投显示器与可见应用窗口
pub fn list_capture_sources() -> Vec<CaptureSourceInfo> {
    #[cfg(windows)]
    {
        win_impl::list_capture_sources_impl()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_at_least_one_monitor_on_windows() {
        let sources = list_capture_sources();
        assert!(
            sources.iter().any(|s| s.kind == CaptureSourceKind::Monitor),
            "Windows 桌面应至少枚举到 1 台显示器"
        );
    }
}
