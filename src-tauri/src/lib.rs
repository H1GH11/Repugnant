use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_positioner::{Position, WindowExt};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB,
};

// Prevents black console windows from flashing when running taskkill
const CREATE_NO_WINDOW: u32 = 0x08000000;
const TRAY_ID: &str = "main-tray";

// Guards against premature blur-destroy while the taskbar still holds focus on spawn
static WINDOW_HAS_FOCUSED: AtomicBool = AtomicBool::new(false);

// --- Windows DPAPI Encryption ---

fn dpapi_encrypt(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &mut in_blob,
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return Err("DPAPI encryption failed.".into());
    }

    let encrypted = unsafe {
        let vec = slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        LocalFree(out_blob.pbData as _);
        vec
    };
    Ok(encrypted)
}

fn dpapi_decrypt(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &mut in_blob,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return Err("DPAPI decryption failed.".into());
    }

    let decrypted = unsafe {
        let vec = slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        LocalFree(out_blob.pbData as _);
        vec
    };
    Ok(decrypted)
}

fn save_encrypted_profile(source_yaml: &Path, target_profile: &Path) -> Result<(), String> {
    let raw = fs::read(source_yaml).map_err(|e| format!("Failed to read Riot YAML: {}", e))?;
    let encrypted = dpapi_encrypt(&raw)?;
    fs::write(target_profile, encrypted).map_err(|e| format!("Failed to write profile: {}", e))
}

fn load_decrypted_profile(profile_path: &Path) -> Result<Vec<u8>, String> {
    let raw = fs::read(profile_path).map_err(|e| format!("Failed to read profile: {}", e))?;
    // Fall back to plaintext for backwards compatibility with unencrypted profiles
    Ok(dpapi_decrypt(&raw).unwrap_or(raw))
}

// --- Path & Profile Helpers ---

fn sanitize_alias(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();

    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() {
        return Err("Account name cannot be empty or contain only invalid characters.".into());
    }
    Ok(cleaned)
}

fn get_app_data_dir() -> Result<PathBuf, String> {
    let app_data = env::var("APPDATA").map_err(|e| e.to_string())?;
    let dir = PathBuf::from(app_data).join("RiotTraySwitcher");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn get_profiles_dir() -> Result<PathBuf, String> {
    let dir = get_app_data_dir()?.join("Profiles");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn get_active_marker_path() -> Result<PathBuf, String> {
    Ok(get_app_data_dir()?.join("active_account.txt"))
}

fn read_active_account() -> Option<String> {
    let name = fs::read_to_string(get_active_marker_path().ok()?)
        .ok()?
        .trim()
        .to_string();
    if name.is_empty() { None } else { Some(name) }
}

fn write_active_account(alias: Option<&str>) {
    if let Ok(path) = get_active_marker_path() {
        match alias {
            Some(name) => { let _ = fs::write(path, name); }
            None => { let _ = fs::remove_file(path); }
        }
    }
}

fn get_riot_settings_path() -> Result<PathBuf, String> {
    let local_app_data = env::var("LOCALAPPDATA").map_err(|e| e.to_string())?;
    Ok(PathBuf::from(local_app_data)
        .join("Riot Games")
        .join("Riot Client")
        .join("Data")
        .join("RiotGamesPrivateSettings.yaml"))
}

fn get_riot_client_exe() -> Result<String, String> {
    let program_data = env::var("PROGRAMDATA").map_err(|e| e.to_string())?;
    let installs_path = PathBuf::from(program_data)
        .join("Riot Games")
        .join("RiotClientInstalls.json");

    let content = fs::read_to_string(&installs_path)
        .map_err(|_| "Could not find RiotClientInstalls.json".to_string())?;
    let json: serde_json::Value = serde_json::from_str(&content).map_err(|e| e.to_string())?;

    json["rc_default"]
        .as_str()
        .or_else(|| json["rc_live"].as_str())
        .map(String::from)
        .ok_or_else(|| "Riot Client path not found in RiotClientInstalls.json".to_string())
}

fn kill_riot_processes() {
    // Intentionally excludes vgc.exe (Vanguard) so a PC reboot is never required
    const TARGETS: [&str; 5] = [
        "RiotClientServices.exe",
        "RiotClientUx.exe",
        "RiotClientUxRender.exe",
        "LeagueClient.exe",
        "VALORANT-Win64-Shipping.exe",
    ];

    for proc_name in TARGETS {
        let _ = Command::new("taskkill")
            .args(["/F", "/IM", proc_name])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }

    // Allow Windows to release file locks on RiotGamesPrivateSettings.yaml
    thread::sleep(Duration::from_millis(600));
}

/// Saves the live Riot YAML back over the currently active profile to keep rotated tokens fresh.
fn backup_active_session(riot_yaml: &Path, skip_alias: Option<&str>) {
    if !riot_yaml.exists() {
        return;
    }
    if let (Some(current), Ok(profiles_dir)) = (read_active_account(), get_profiles_dir()) {
        if skip_alias != Some(current.as_str()) {
            let current_profile = profiles_dir.join(format!("{}.yaml", current));
            if current_profile.exists() {
                let _ = save_encrypted_profile(riot_yaml, &current_profile);
            }
        }
    }
}

fn get_saved_account_names() -> Vec<String> {
    let Ok(dir) = get_profiles_dir() else { return vec![]; };
    let Ok(entries) = fs::read_dir(dir) else { return vec![]; };

    let mut accounts: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("yaml") {
                path.file_stem().and_then(|s| s.to_str()).map(String::from)
            } else {
                None
            }
        })
        .collect();

    accounts.sort();
    accounts
}

// --- Tray Menu & On-Demand Popup Window ---

fn build_tray_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    let accounts = get_saved_account_names();
    let active = read_active_account();

    if !accounts.is_empty() {
        for alias in accounts {
            let label = if active.as_deref() == Some(&alias) {
                format!("● {}", alias)
            } else {
                format!("Switch: {}", alias)
            };
            let item = MenuItem::with_id(app, format!("switch:{}", alias), label, true, None::<&str>)?;
            menu.append(&item)?;
        }
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }

    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    menu.append(&quit)?;
    Ok(menu)
}

fn refresh_tray_menu(app: &AppHandle) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        if let Ok(menu) = build_tray_menu(app) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}

/// Creates the WebView on demand and destroys it when closed to keep idle RAM minimal.
fn toggle_popup_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.destroy();
        return;
    }

    WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);

    if let Ok(window) = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("repugnant")
        .inner_size(380.0, 680.0)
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
        let _ = window.set_focus();
    }
}

// --- Core Switch Logic ---

fn switch_account_internal(alias: &str) -> Result<String, String> {
    let target_profile = get_profiles_dir()?.join(format!("{}.yaml", alias));
    if !target_profile.exists() {
        return Err(format!("Saved profile '{}' does not exist.", alias));
    }

    let riot_yaml = get_riot_settings_path()?;
    let riot_exe = get_riot_client_exe()?;

    kill_riot_processes();
    backup_active_session(&riot_yaml, Some(alias));

    let decrypted_yaml = load_decrypted_profile(&target_profile)?;
    fs::write(&riot_yaml, decrypted_yaml)
        .map_err(|e| format!("Failed to swap session file: {}", e))?;

    write_active_account(Some(alias));

    Command::new(&riot_exe)
        .spawn()
        .map_err(|e| format!("Failed to launch Riot Client: {}", e))?;

    Ok(format!("Switched to '{}'", alias))
}

// --- Tauri Commands ---

#[tauri::command]
fn get_active_account() -> Option<String> {
    read_active_account()
}

#[tauri::command]
fn list_accounts() -> Result<Vec<String>, String> {
    Ok(get_saved_account_names())
}

#[tauri::command]
fn save_account(app: AppHandle, alias: String) -> Result<String, String> {
    let safe_alias = sanitize_alias(&alias)?;
    let riot_yaml = get_riot_settings_path()?;
    if !riot_yaml.exists() {
        return Err("No active Riot session found. Log in with 'Stay signed in' first.".into());
    }

    let target_path = get_profiles_dir()?.join(format!("{}.yaml", safe_alias));
    save_encrypted_profile(&riot_yaml, &target_path)?;

    write_active_account(Some(&safe_alias));
    refresh_tray_menu(&app);
    Ok(format!("Saved encrypted session as '{}'", safe_alias))
}

#[tauri::command]
fn switch_account(app: AppHandle, alias: String) -> Result<String, String> {
    let res = switch_account_internal(&alias)?;
    refresh_tray_menu(&app);
    Ok(res)
}

#[tauri::command]
fn new_login(app: AppHandle) -> Result<String, String> {
    let riot_yaml = get_riot_settings_path()?;
    let riot_exe = get_riot_client_exe()?;

    kill_riot_processes();
    backup_active_session(&riot_yaml, None);

    if riot_yaml.exists() {
        fs::remove_file(&riot_yaml).map_err(|e| format!("Failed to clear session: {}", e))?;
    }

    write_active_account(None);
    refresh_tray_menu(&app);

    Command::new(&riot_exe)
        .spawn()
        .map_err(|e| format!("Failed to launch Riot Client: {}", e))?;

    Ok("Ready for new login".into())
}

#[tauri::command]
fn rename_account(app: AppHandle, old_alias: String, new_alias: String) -> Result<String, String> {
    let safe_new = sanitize_alias(&new_alias)?;
    let dir = get_profiles_dir()?;
    let old_path = dir.join(format!("{}.yaml", old_alias));
    let new_path = dir.join(format!("{}.yaml", safe_new));

    if !old_path.exists() {
        return Err(format!("Profile '{}' not found.", old_alias));
    }
    if new_path.exists() {
        return Err(format!("A profile named '{}' already exists.", safe_new));
    }

    fs::rename(&old_path, &new_path).map_err(|e| format!("Failed to rename: {}", e))?;

    if read_active_account().as_deref() == Some(&old_alias) {
        write_active_account(Some(&safe_new));
    }

    refresh_tray_menu(&app);
    Ok(format!("Renamed '{}' to '{}'", old_alias, safe_new))
}

#[tauri::command]
fn delete_account(app: AppHandle, alias: String) -> Result<String, String> {
    let path = get_profiles_dir()?.join(format!("{}.yaml", alias));
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("Failed to delete: {}", e))?;
    }

    if read_active_account().as_deref() == Some(&alias) {
        write_active_account(None);
    }

    refresh_tray_menu(&app);
    Ok(format!("Deleted '{}'", alias))
}

// --- App Entry Point ---

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            toggle_popup_window(app);
        }))
        .plugin(tauri_plugin_positioner::init())
        .setup(|app| {
            let menu = build_tray_menu(app.handle())?;

            TrayIconBuilder::with_id(TRAY_ID)
                .icon(app.default_window_icon().unwrap().clone())
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let id = event.id.as_ref();
                    if id == "quit" {
                        app.exit(0);
                    } else if let Some(alias) = id.strip_prefix("switch:") {
                        let _ = switch_account_internal(alias);
                        refresh_tray_menu(app);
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
                        let app_handle = tray.app_handle().clone();
                        let handle = app_handle.clone();
                        let _ = app_handle.run_on_main_thread(move || {
                            toggle_popup_window(&handle);
                        });
                    }
                })
                .build(app)?;

            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.destroy();
            }
            WindowEvent::Focused(true) => {
                WINDOW_HAS_FOCUSED.store(true, Ordering::SeqCst);
            }
            WindowEvent::Focused(false) => {
                if WINDOW_HAS_FOCUSED.load(Ordering::SeqCst) {
                    let _ = window.destroy();
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_active_account,
            save_account,
            switch_account,
            list_accounts,
            new_login,
            rename_account,
            delete_account
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    // Keep tray process alive when the popup window is destroyed
    app.run(|_app_handle, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}