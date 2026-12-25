use crate::profiles::{
    get_ordered_account_names_in_dir, get_profiles_dir, load_config, read_active_account,
};
use crate::riot::{switch_account_internal, SwitchOutcome};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
};
use tauri_plugin_positioner::{Position, WindowExt};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
};

pub const TRAY_ID: &str = "main-tray";
const BLUR_TOGGLE_DEBOUNCE: Duration = Duration::from_millis(300);
const POPUP_WIDTH: f64 = 380.0;
const POPUP_HEIGHT: f64 = 680.0;

// Guards against premature blur-destroy while the taskbar still holds focus on spawn
static WINDOW_HAS_FOCUSED: AtomicBool = AtomicBool::new(false);
// Prevents a tray click from immediately reopening the popup right after blur destroyed it
static LAST_BLUR_DESTROY: Mutex<Option<Instant>> = Mutex::new(None);

pub fn show_error_dialog(title: &str, message: &str) {
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let msg_w: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            msg_w.as_ptr(),
            title_w.as_ptr(),
            MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND,
        );
    }
}

pub fn mark_window_focused() {
    WINDOW_HAS_FOCUSED.store(true, Ordering::SeqCst);
}

pub fn handle_window_blur(window: &Window) {
    if WINDOW_HAS_FOCUSED.load(Ordering::SeqCst) {
        WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = LAST_BLUR_DESTROY.lock() {
            *guard = Some(Instant::now());
        }
        let _ = window.destroy();
    }
}

fn clear_last_blur_destroy() {
    if let Ok(mut guard) = LAST_BLUR_DESTROY.lock() {
        *guard = None;
    }
}

fn was_recently_dismissed_by_blur() -> bool {
    if let Ok(mut guard) = LAST_BLUR_DESTROY.lock()
        && let Some(at) = guard.take() {
            return at.elapsed() < BLUR_TOGGLE_DEBOUNCE;
        }
    false
}

pub fn destroy_popup_window(app: &AppHandle) {
    WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
    clear_last_blur_destroy();
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.destroy();
    }
}

#[allow(clippy::too_many_arguments)]
pub fn clamp_position_to_work_area(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    area_x: i32,
    area_y: i32,
    area_w: i32,
    area_h: i32,
) -> (i32, i32) {
    let max_x = area_x + (area_w - w).max(0);
    let max_y = area_y + (area_h - h).max(0);
    (x.clamp(area_x, max_x), y.clamp(area_y, max_y))
}

fn clamp_window_to_monitor(window: &WebviewWindow) {
    let (Ok(Some(monitor)), Ok(pos), Ok(size)) = (
        window.current_monitor(),
        window.outer_position(),
        window.outer_size(),
    ) else {
        return;
    };

    let area = monitor.work_area();
    let (cx, cy) = clamp_position_to_work_area(
        pos.x,
        pos.y,
        size.width as i32,
        size.height as i32,
        area.position.x,
        area.position.y,
        area.size.width as i32,
        area.size.height as i32,
    );
    if cx != pos.x || cy != pos.y {
        let _ = window.set_position(PhysicalPosition::new(cx, cy));
    }
}

pub fn open_profiles_folder() -> Result<(), String> {
    let dir = get_profiles_dir()?;
    Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map_err(|e| format!("Failed to open profiles folder: {}", e))?;
    Ok(())
}

pub fn build_tray_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    let config = load_config();
    let accounts = get_profiles_dir()
        .map(|dir| get_ordered_account_names_in_dir(&dir, &config))
        .unwrap_or_default();
    let active = read_active_account();

    if !accounts.is_empty() {
        for alias in accounts {
            let tag_suffix = config
                .accounts
                .get(&alias)
                .and_then(|m| m.tag.as_deref())
                .map(|t| format!(" [{}]", t))
                .unwrap_or_default();
            let label = if active.as_deref() == Some(&alias) {
                format!("● {}{}", alias, tag_suffix)
            } else {
                format!("Switch: {}{}", alias, tag_suffix)
            };
            let item =
                MenuItem::with_id(app, format!("switch:{}", alias), label, true, None::<&str>)?;
            menu.append(&item)?;
        }
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }

    let open_folder =
        MenuItem::with_id(app, "open_folder", "Open Profiles Folder", true, None::<&str>)?;
    menu.append(&open_folder)?;

    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    menu.append(&quit)?;
    Ok(menu)
}

pub fn refresh_tray_menu(app: &AppHandle) {
    if let Some(tray) = app.tray_by_id(TRAY_ID)
        && let Ok(menu) = build_tray_menu(app) {
            let _ = tray.set_menu(Some(menu));
        }
}

/// Creates the WebView on demand and destroys it when closed to keep idle RAM minimal.
pub fn toggle_popup_window(app: &AppHandle) {
    if app.get_webview_window("main").is_some() {
        destroy_popup_window(app);
        return;
    }

    WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
    clear_last_blur_destroy();

    if let Ok(window) = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Repugnant")
        .inner_size(POPUP_WIDTH, POPUP_HEIGHT)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .disable_drag_drop_handler()
        .visible(true)
        .build()
    {
        let _ = window.move_window(Position::TrayCenter);
        clamp_window_to_monitor(&window);
        let _ = window.set_focus();
    }
}

pub fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let menu = build_tray_menu(app.handle())?;

    let mut tray_builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let id = event.id.as_ref();
            if id == "quit" {
                app.exit(0);
            } else if id == "open_folder" {
                if let Err(err) = open_profiles_folder() {
                    show_error_dialog("Repugnant", &err);
                }
            } else if let Some(alias) = id.strip_prefix("switch:") {
                let alias = alias.to_string();
                let app_handle = app.clone();
                thread::spawn(move || match switch_account_internal(&alias, false) {
                    Ok(SwitchOutcome::Done(_)) => {
                        refresh_tray_menu(&app_handle);
                    }
                    Ok(SwitchOutcome::GameRunning(games)) => {
                        show_error_dialog(
                            "Repugnant — Game Running",
                            &format!(
                                "{} is currently running.\n\nClose the game first, or open Repugnant's popup window to confirm switching anyway.",
                                games.join(", ")
                            ),
                        );
                    }
                    Err(err) => {
                        show_error_dialog("Repugnant — Switch Failed", &err);
                    }
                });
            }
        })
        .on_tray_icon_event(|tray, event| {
            tauri_plugin_positioner::on_tray_event(tray.app_handle(), &event);

            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                if was_recently_dismissed_by_blur() {
                    return;
                }
                let app_handle = tray.app_handle().clone();
                let handle = app_handle.clone();
                let _ = app_handle.run_on_main_thread(move || {
                    toggle_popup_window(&handle);
                });
            }
        });

    if let Some(icon) = app.default_window_icon() {
        tray_builder = tray_builder.icon(icon.clone());
    }

    tray_builder.build(app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_position_stays_inside_work_area() {
        assert_eq!(
            clamp_position_to_work_area(-50, -10, 380, 400, 0, 0, 1920, 1040),
            (0, 0)
        );
        assert_eq!(
            clamp_position_to_work_area(1800, 900, 380, 400, 0, 0, 1920, 1040),
            (1540, 640)
        );
        assert_eq!(
            clamp_position_to_work_area(500, 200, 380, 400, 0, 0, 1920, 1040),
            (500, 200)
        );
    }
}
