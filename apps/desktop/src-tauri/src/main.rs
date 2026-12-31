// 在 Release 版本隐藏 Windows 控制台黑框
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// 老旧离线 Windows 10 缺失 WebView2 运行时时的原生中文友好引导（避免无响应静默退出）
#[cfg(windows)]
fn ensure_webview2_or_guide() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const GUID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";

    let keys = [
        format!(r"HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{GUID}"),
        format!(r"HKLM\SOFTWARE\Microsoft\EdgeUpdate\Clients\{GUID}"),
        format!(r"HKCU\SOFTWARE\Microsoft\EdgeUpdate\Clients\{GUID}"),
    ];

    for key in &keys {
        if let Ok(out) = std::process::Command::new("reg")
            .args(["query", key, "/v", "pv"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if text.contains("pv") && !text.contains("0.0.0.0") {
                    return true;
                }
            }
        }
    }

    // 缺失 WebView2 Runtime 时通过原生 Windows 对话框给出明确中文指引并可选直达微软官网下载
    let ps_script = r#"
Add-Type -AssemblyName System.Windows.Forms
$res = [System.Windows.Forms.MessageBox]::Show(
    "当前系统缺少 Microsoft Edge WebView2 运行时组件，HeyoSync 界面无法启动。`n`n点击「确定」将打开微软官方常青安装器下载页，安装完成后重新打开 HeyoSync 即可。",
    "HeyoSync 缺少 WebView2 组件",
    [System.Windows.Forms.MessageBoxButtons]::OKCancel,
    [System.Windows.Forms.MessageBoxIcon]::Warning
)
if ($res -eq [System.Windows.Forms.DialogResult]::OK) {
    Start-Process "https://developer.microsoft.com/zh-cn/microsoft-edge/webview2/#download-section"
}
"#;
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", ps_script])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    false
}

fn main() {
    #[cfg(windows)]
    if !ensure_webview2_or_guide() {
        return;
    }

    heyosync_desktop_lib::run();
}
