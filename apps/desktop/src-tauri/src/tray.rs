//! 系统托盘与 WebView2 销毁/重建真轻量生命周期管理

use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder,
};

pub const MAIN_WINDOW_LABEL: &str = "main";

/// 标记是否由用户主动从托盘退出程序（区分仅关闭主窗口销毁 WebView2）
pub static ALLOW_APP_EXIT: AtomicBool = AtomicBool::new(false);

/// 打开已有主窗口，若窗口已被销毁释放则瞬时重建 WebView2 窗口
pub fn show_or_recreate_main_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return Ok(());
    }

    let win = WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
        .title("HeyoSync")
        .inner_size(800.0, 468.0)
        .min_inner_size(680.0, 420.0)
        .center()
        .resizable(true)
        .build()?;

    attach_destroy_on_close(&win);
    let _ = win.set_focus();
    Ok(())
}

/// 绑定窗口关闭事件：销毁窗口彻底释放 WebView2 进程组，保持 Rust 后端托盘常驻
pub fn attach_destroy_on_close(win: &tauri::WebviewWindow) {
    let win_clone = win.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            if !ALLOW_APP_EXIT.load(Ordering::SeqCst) {
                api.prevent_close();
                let _ = win_clone.destroy();
            }
        }
    });
}

fn build_tray_menu(app: &AppHandle, lang: &str) -> tauri::Result<Menu<tauri::Wry>> {
    let is_en = lang.eq_ignore_ascii_case("en");
    let open_item = MenuItem::with_id(
        app,
        "open",
        if is_en { "Open HeyoSync" } else { "打开 HeyoSync 主窗口" },
        true,
        None::<&str>,
    )?;
    let about_item = MenuItem::with_id(
        app,
        "about",
        if is_en { "About & Check Updates" } else { "关于与检查更新" },
        true,
        None::<&str>,
    )?;
    let recover_item = MenuItem::with_id(
        app,
        "recover_audio",
        if is_en { "Restore PC Default Audio" } else { "一键恢复电脑默认声音" },
        true,
        None::<&str>,
    )?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(
        app,
        "quit",
        if is_en { "Quit HeyoSync" } else { "退出 HeyoSync" },
        true,
        None::<&str>,
    )?;
    Menu::with_items(app, &[&open_item, &about_item, &recover_item, &sep, &quit_item])
}

/// 切换界面语言时动态刷新托盘菜单与悬停提示
pub fn update_tray_language(app: &AppHandle, lang: &str) {
    let is_en = lang.eq_ignore_ascii_case("en");
    if let Some(tray) = app.tray_by_id("heyosync-tray") {
        if let Ok(menu) = build_tray_menu(app, lang) {
            let _ = tray.set_menu(Some(menu));
        }
        let _ = tray.set_tooltip(Some(if is_en {
            "HeyoSync · LAN Screen Casting"
        } else {
            "HeyoSync · 局域网投屏"
        }));
    }
}

/// 初始化系统托盘与急救菜单
pub fn setup_tray(app: &AppHandle, lang: &str) -> tauri::Result<()> {
    let menu = build_tray_menu(app, lang)?;
    let is_en = lang.eq_ignore_ascii_case("en");

    let mut builder = TrayIconBuilder::with_id("heyosync-tray")
        .tooltip(if is_en {
            "HeyoSync · LAN Screen Casting"
        } else {
            "HeyoSync · 局域网投屏"
        })
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => {
                let _ = show_or_recreate_main_window(app);
            }
            "about" => {
                let had_win = app.get_webview_window(MAIN_WINDOW_LABEL).is_some();
                let _ = show_or_recreate_main_window(app);
                let app_clone = app.clone();
                if had_win {
                    let _ = app_clone.emit("heyosync://open-about", ());
                } else {
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                        let _ = app_clone.emit("heyosync://open-about", ());
                    });
                }
            }
            "recover_audio" => {
                let _ = heyosync_capture::force_recover_system_audio();
            }
            "quit" => {
                let app_clone = app.clone();
                tauri::async_runtime::spawn(async move {
                    crate::graceful_quit(app_clone).await;
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = show_or_recreate_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}
