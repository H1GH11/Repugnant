use crate::autostart::{is_autostart_enabled, set_autostart, sync_autostart_path_if_enabled};
use crate::build_state_value;
use crate::profiles::{get_ordered_account_names_in_dir, get_profiles_dir, load_config, read_active_account};
use crate::riot::{switch_account_internal, SwitchOutcome};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::PageLoadEvent,
    AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    Window,
};
use tauri_plugin_positioner::{Position, WindowExt};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
};

pub const TRAY_ID: &str = "main-tray";
const BLUR_TOGGLE_DEBOUNCE: Duration = Duration::from_millis(300);
const POPUP_WIDTH: f64 = 380.0;
const POPUP_HEIGHT: f64 = 680.0;

// Guards against premature blur-hide while the taskbar still holds focus on show
static WINDOW_HAS_FOCUSED: AtomicBool = AtomicBool::new(false);
// Prevents a tray click from immediately reopening the popup right after blur hid it
static LAST_BLUR_HIDE: Mutex<Option<Instant>> = Mutex::new(None);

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

fn set_webview_memory_level(window: &WebviewWindow, low: bool) {
    let _ = window.with_webview(move |webview| {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        };
        use windows_core::Interface;

        let Ok(core) = (unsafe { webview.controller().CoreWebView2() }) else {
            return;
        };
        if let Ok(core19) = core.cast::<ICoreWebView2_19>() {
            let level = if low {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            };
            let _ = unsafe { core19.SetMemoryUsageTargetLevel(level) };
        }
    });
}

fn encode_js_json(json: &str) -> String {
    json.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

pub fn mark_window_focused() {
    WINDOW_HAS_FOCUSED.store(true, Ordering::SeqCst);
}

pub fn handle_window_blur(window: &Window) {
    if WINDOW_HAS_FOCUSED.load(Ordering::SeqCst) && window.is_visible().unwrap_or(false) {
        WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = LAST_BLUR_HIDE.lock() {
            *guard = Some(Instant::now());
        }
        let _ = window.hide();
        if let Some(wv) = window.app_handle().get_webview_window("main") {
            set_webview_memory_level(&wv, true);
        }
    }
}

fn clear_last_blur_hide() {
    if let Ok(mut guard) = LAST_BLUR_HIDE.lock() {
        *guard = None;
    }
}

fn was_recently_dismissed_by_blur() -> bool {
    if let Ok(mut guard) = LAST_BLUR_HIDE.lock()
        && let Some(at) = guard.take()
    {
        return at.elapsed() < BLUR_TOGGLE_DEBOUNCE;
    }
    false
}

pub fn hide_popup_window(app: &AppHandle) {
    WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
    clear_last_blur_hide();
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
        set_webview_memory_level(&window, true);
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

    let autostart = CheckMenuItem::with_id(
        app,
        "autostart",
        "Start with Windows",
        true,
        is_autostart_enabled(),
        None::<&str>,
    )?;
    menu.append(&autostart)?;

    let open_folder =
        MenuItem::with_id(app, "open_folder", "Open Profiles Folder", true, None::<&str>)?;
    menu.append(&open_folder)?;

    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    menu.append(&quit)?;
    Ok(menu)
}

pub fn refresh_tray_menu(app: &AppHandle) {
    if let Some(tray) = app.tray_by_id(TRAY_ID)
        && let Ok(menu) = build_tray_menu(app)
    {
        let _ = tray.set_menu(Some(menu));
    }
}

/// Pre-creates the WebView2 popup hidden so tray clicks open instantaneously.
fn create_popup_window(app: &AppHandle, visible: bool) -> Option<WebviewWindow> {
    let mut builder =
        WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
            .title("Repugnant")
            .inner_size(POPUP_WIDTH, POPUP_HEIGHT)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(true)
            .disable_drag_drop_handler()
            .visible(visible)
            .on_page_load(|window, payload| {
                if matches!(payload.event(), PageLoadEvent::Finished)
                    && !window.is_visible().unwrap_or(false)
                {
                    set_webview_memory_level(&window, true);
                }
            });

    if let Ok(state) = build_state_value()
        && let Ok(raw_json) = serde_json::to_string(&state)
    {
        let script = format!("window.__INITIAL_STATE__ = {};", encode_js_json(&raw_json));
        builder = builder.initialization_script(&script);
    }

    builder.build().ok()
}

fn show_popup_window(app: &AppHandle) {
    WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
    clear_last_blur_hide();

    if let Some(window) = app.get_webview_window("main") {
        set_webview_memory_level(&window, false);
        let _ = window.move_window(Position::TrayCenter);
        clamp_window_to_monitor(&window);
        let _ = window.show();
        let _ = window.set_focus();
        if let Ok(state) = build_state_value() {
            let _ = window.emit("popup-shown", state);
        }
        return;
    }

    // Fallback in case the window was destroyed externally
    if let Some(window) = create_popup_window(app, true) {
        let _ = window.move_window(Position::TrayCenter);
        clamp_window_to_monitor(&window);
        let _ = window.set_focus();
    }
}

/// Toggles the pre-warmed WebView2 popup via hide/show for instant opens.
pub fn toggle_popup_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main")
        && window.is_visible().unwrap_or(false)
    {
        hide_popup_window(app);
        return;
    }
    show_popup_window(app);
}

pub fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    sync_autostart_path_if_enabled();
    let menu = build_tray_menu(app.handle())?;

    let mut tray_builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let id = event.id.as_ref();
            if id == "quit" {
                app.exit(0);
            } else if id == "autostart" {
                let next = !is_autostart_enabled();
                if let Err(err) = set_autostart(next) {
                    show_error_dialog("Repugnant", &err);
                }
                refresh_tray_menu(app);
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

    // Pre-warm the popup hidden right after the tray icon is visible
    let _ = create_popup_window(app.handle(), false);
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

    #[test]
    fn encode_js_json_escapes_line_separators() {
        let input = "{\"a\":\"x\u{2028}y\u{2029}z\"}";
        assert_eq!(encode_js_json(input), "{\"a\":\"x\\u2028y\\u2029z\"}");
    }
}
