use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use serde_json::{json, Value};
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
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
};

// Prevents black console windows from flashing when running taskkill / tasklist
const CREATE_NO_WINDOW: u32 = 0x08000000;
const TRAY_ID: &str = "main-tray";
const DPAPI_MAGIC: &[u8] = b"RPGNT1\0";
const BLUR_TOGGLE_DEBOUNCE: Duration = Duration::from_millis(300);
const PROCESS_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(150);
const MAX_ALIAS_LEN: usize = 64;

// Intentionally excludes vgc.exe / vgtray.exe (Vanguard) so a PC reboot is never required
const RIOT_PROCESSES: [&str; 9] = [
    "RiotClientServices.exe",
    "RiotClientUx.exe",
    "RiotClientUxRender.exe",
    "RiotClientCrashHandler.exe",
    "LeagueClient.exe",
    "LeagueClientUx.exe",
    "LeagueClientUxRender.exe",
    "League of Legends.exe",
    "VALORANT-Win64-Shipping.exe",
];

const GAME_PROCESSES: [(&str, &str); 3] = [
    ("VALORANT-Win64-Shipping.exe", "VALORANT"),
    ("League of Legends.exe", "League of Legends"),
    ("LeagueClient.exe", "League Client"),
];

// Guards against premature blur-destroy while the taskbar still holds focus on spawn
static WINDOW_HAS_FOCUSED: AtomicBool = AtomicBool::new(false);
// Prevents a tray click from immediately reopening the popup right after blur destroyed it
static LAST_BLUR_DESTROY: Mutex<Option<Instant>> = Mutex::new(None);
// Prevents overlapping switch / new-login operations from racing on Riot files
static SWITCH_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct SwitchGuard;

impl SwitchGuard {
    fn acquire() -> Result<Self, String> {
        if SWITCH_IN_PROGRESS
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("Another account switch is already in progress.".into());
        }
        Ok(Self)
    }
}

impl Drop for SwitchGuard {
    fn drop(&mut self) {
        SWITCH_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

fn show_error_dialog(title: &str, message: &str) {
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

// --- Windows DPAPI Encryption ---

fn dpapi_encrypt(data: &[u8]) -> Result<Vec<u8>, String> {
    let len = u32::try_from(data.len()).map_err(|_| "Data too large to encrypt.".to_string())?;
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: len,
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
    let len = u32::try_from(data.len()).map_err(|_| "Data too large to decrypt.".to_string())?;
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: len,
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

fn unique_temp_path(target: &Path) -> Result<PathBuf, String> {
    let parent = target
        .parent()
        .ok_or_else(|| "Target path has no parent directory.".to_string())?;
    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{}.{}.{}.tmp", file_name, std::process::id(), seq)))
}

fn write_atomic(target: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create directory: {}", e))?;
    }
    let tmp_path = unique_temp_path(target)?;
    if let Err(e) = fs::write(&tmp_path, data) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write temporary file: {}", e));
    }
    if let Err(e) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to finalize write: {}", e));
    }
    Ok(())
}

fn rename_case_only(old_path: &Path, new_path: &Path) -> Result<(), String> {
    let tmp_path = unique_temp_path(old_path)?;
    fs::rename(old_path, &tmp_path).map_err(|e| format!("Failed to rename: {}", e))?;
    if let Err(e) = fs::rename(&tmp_path, new_path) {
        let _ = fs::rename(&tmp_path, old_path);
        return Err(format!("Failed to rename: {}", e));
    }
    Ok(())
}

fn looks_like_plaintext_yaml(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.contains(&0) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    text.contains(':')
        && text
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
}

fn save_encrypted_bytes(raw: &[u8], target_profile: &Path) -> Result<(), String> {
    let encrypted = dpapi_encrypt(raw)?;
    let mut payload = Vec::with_capacity(DPAPI_MAGIC.len() + encrypted.len());
    payload.extend_from_slice(DPAPI_MAGIC);
    payload.extend_from_slice(&encrypted);
    write_atomic(target_profile, &payload)
}

fn load_decrypted_profile(profile_path: &Path) -> Result<Vec<u8>, String> {
    let raw = fs::read(profile_path).map_err(|e| format!("Failed to read profile: {}", e))?;
    if let Some(ciphertext) = raw.strip_prefix(DPAPI_MAGIC) {
        return dpapi_decrypt(ciphertext).map_err(|_| {
            "Failed to decrypt saved profile. It may be corrupted or encrypted by a different Windows user.".into()
        });
    }

    // Backwards compatibility for legacy unheadered DPAPI or plaintext profiles
    match dpapi_decrypt(&raw) {
        Ok(decrypted) => Ok(decrypted),
        Err(_) if looks_like_plaintext_yaml(&raw) => Ok(raw),
        Err(_) => Err(
            "Failed to decrypt saved profile. It may be corrupted or encrypted by a different Windows user.".into(),
        ),
    }
}

// --- Riot YAML Session Inspection ---

fn unquote_yaml_scalar(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn parse_persist_cookies(yaml: &str) -> Vec<(String, String)> {
    let mut cookies = Vec::new();
    let mut persist_indent: Option<usize> = None;
    let mut cookies_indent: Option<usize> = None;
    let mut item_indent: Option<usize> = None;
    let mut cur_name: Option<String> = None;
    let mut cur_value: Option<String> = None;

    let flush_cookie = |name: &mut Option<String>,
                        value: &mut Option<String>,
                        out: &mut Vec<(String, String)>| {
        if let Some(n) = name.take() {
            if !n.is_empty() {
                out.push((n, value.take().unwrap_or_default()));
                return;
            }
        }
        value.take();
    };

    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches([' ', '\t']).len();

        if let Some(p_ind) = persist_indent {
            if indent <= p_ind {
                flush_cookie(&mut cur_name, &mut cur_value, &mut cookies);
                persist_indent = None;
                cookies_indent = None;
                item_indent = None;
            }
        }

        if let Some(c_ind) = cookies_indent {
            if indent < c_ind || (indent == c_ind && !trimmed.starts_with('-')) {
                flush_cookie(&mut cur_name, &mut cur_value, &mut cookies);
                cookies_indent = None;
                item_indent = None;
            }
        }

        if persist_indent.is_none() {
            if let Some(rest) = trimmed.strip_prefix("persist:") {
                if rest.trim().is_empty() {
                    persist_indent = Some(indent);
                }
            }
            continue;
        }

        if cookies_indent.is_none() {
            if let Some(rest) = trimmed.strip_prefix("cookies:") {
                if rest.trim().is_empty() {
                    cookies_indent = Some(indent);
                }
            }
            continue;
        }

        let kv_line = if let Some(after_dash) = trimmed.strip_prefix('-') {
            if after_dash.is_empty() || after_dash.starts_with([' ', '\t']) {
                let starts_new_item = item_indent.is_none_or(|i_ind| indent <= i_ind);
                if starts_new_item {
                    flush_cookie(&mut cur_name, &mut cur_value, &mut cookies);
                    item_indent = Some(indent);
                }
                after_dash.trim()
            } else {
                trimmed
            }
        } else {
            trimmed
        };

        if item_indent.is_some() {
            if let Some((key, val)) = kv_line.split_once(':') {
                match key.trim() {
                    "name" => cur_name = Some(unquote_yaml_scalar(val).to_string()),
                    "value" => cur_value = Some(unquote_yaml_scalar(val).to_string()),
                    _ => {}
                }
            }
        }
    }

    flush_cookie(&mut cur_name, &mut cur_value, &mut cookies);
    cookies
}

fn extract_cookie_value(yaml: &str, cookie_name: &str) -> Option<String> {
    parse_persist_cookies(yaml)
        .into_iter()
        .find(|(name, value)| name == cookie_name && !value.is_empty())
        .map(|(_, value)| value)
}

fn has_persisted_session(yaml_bytes: &[u8]) -> bool {
    if yaml_bytes.is_empty() || yaml_bytes.contains(&0) {
        return false;
    }
    let Ok(yaml) = std::str::from_utf8(yaml_bytes) else {
        return false;
    };
    extract_cookie_value(yaml, "ssid").is_some()
}

fn should_backup_active_session(new_bytes: &[u8], existing_profile: &Path) -> bool {
    if !has_persisted_session(new_bytes) {
        return false;
    }
    let Ok(old_bytes) = load_decrypted_profile(existing_profile) else {
        return false;
    };
    if let (Ok(old_yaml), Ok(new_yaml)) = (
        std::str::from_utf8(&old_bytes),
        std::str::from_utf8(new_bytes),
    ) {
        if let (Some(old_sub), Some(new_sub)) = (
            extract_cookie_value(old_yaml, "sub"),
            extract_cookie_value(new_yaml, "sub"),
        ) {
            if old_sub != new_sub {
                return false;
            }
        }
    }
    true
}

// --- Path & Profile Helpers ---

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn sanitize_alias(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err("Account name cannot be empty.".into());
    }
    if trimmed.chars().count() > MAX_ALIAS_LEN {
        return Err(format!("Account name must be {} characters or fewer.", MAX_ALIAS_LEN));
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err("Account name cannot contain \\ / : * ? \" < > | or control characters.".into());
    }
    if is_windows_reserved_name(trimmed) {
        return Err(format!("'{}' is a reserved Windows name.", trimmed));
    }
    Ok(trimmed.to_string())
}

fn resolve_profile_path(dir: &Path, alias: &str) -> Result<PathBuf, String> {
    if alias.is_empty()
        || alias == "."
        || alias == ".."
        || alias.chars().any(|c| {
            c.is_control()
                || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return Err("Invalid account name.".into());
    }
    if is_windows_reserved_name(alias) {
        return Err(format!("'{}' is a reserved Windows name.", alias));
    }
    let path = dir.join(format!("{}.yaml", alias));
    if path.parent() != Some(dir) {
        return Err("Invalid account path.".into());
    }
    Ok(path)
}

fn find_existing_profile_stem(dir: &Path, target_alias: &str) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("yaml") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if stem.eq_ignore_ascii_case(target_alias) {
                    return Some(stem.to_string());
                }
            }
        }
    }
    None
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
            Some(name) => { let _ = write_atomic(&path, name.as_bytes()); }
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

fn extract_riot_exe_candidates(json: &Value) -> Vec<String> {
    let mut candidates = Vec::new();
    for key in ["rc_default", "rc_live", "rc_beta", "rc_esports"] {
        if let Some(path) = json.get(key).and_then(|v| v.as_str()) {
            let trimmed = path.trim();
            if !trimmed.is_empty() && !candidates.iter().any(|c| c == trimmed) {
                candidates.push(trimmed.to_string());
            }
        }
    }
    candidates
}

fn default_riot_client_paths() -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from(
        r"C:\Riot Games\Riot Client\RiotClientServices.exe",
    )];
    for var in ["PROGRAMFILES", "PROGRAMFILES(X86)"] {
        if let Ok(base) = env::var(var) {
            paths.push(
                PathBuf::from(base)
                    .join("Riot Games")
                    .join("Riot Client")
                    .join("RiotClientServices.exe"),
            );
        }
    }
    paths
}

fn get_riot_client_exe() -> Result<String, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(program_data) = env::var("PROGRAMDATA") {
        let installs_path = PathBuf::from(program_data)
            .join("Riot Games")
            .join("RiotClientInstalls.json");
        if let Ok(content) = fs::read_to_string(&installs_path) {
            if let Ok(json) = serde_json::from_str::<Value>(&content) {
                for path in extract_riot_exe_candidates(&json) {
                    candidates.push(PathBuf::from(path));
                }
            }
        }
    }

    candidates.extend(default_riot_client_paths());

    for path in candidates {
        if path.is_file() {
            return Ok(path.to_string_lossy().to_string());
        }
    }

    Err("Could not find RiotClientServices.exe. Make sure Riot Client is installed.".into())
}

fn parse_tasklist_csv(output: &str) -> HashSet<String> {
    let mut running = HashSet::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('"') {
            if let Some(end_quote) = rest.find('"') {
                let name = &rest[..end_quote];
                if !name.is_empty() {
                    running.insert(name.to_ascii_lowercase());
                }
            }
        }
    }
    running
}

fn list_running_processes() -> Result<HashSet<String>, String> {
    let output = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to inspect running processes: {}", e))?;

    if !output.status.success() {
        return Err("Failed to query running processes.".into());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_tasklist_csv(&stdout))
}

fn find_running_games(running: &HashSet<String>) -> Vec<String> {
    let mut games = Vec::new();
    for (exe, label) in GAME_PROCESSES {
        if running.contains(&exe.to_ascii_lowercase()) && !games.iter().any(|g| g == label) {
            games.push(label.to_string());
        }
    }
    games
}

fn find_running_riot_processes(running: &HashSet<String>) -> Vec<&'static str> {
    RIOT_PROCESSES
        .into_iter()
        .filter(|name| running.contains(&name.to_ascii_lowercase()))
        .collect()
}

fn kill_riot_processes() -> Result<(), String> {
    let running = list_running_processes()?;
    let to_kill = find_running_riot_processes(&running);
    if to_kill.is_empty() {
        return Ok(());
    }

    let mut access_denied = false;
    for proc_name in to_kill {
        if let Ok(output) = Command::new("taskkill")
            .args(["/F", "/IM", proc_name])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
                if stderr.contains("access") || stderr.contains("denied") {
                    access_denied = true;
                }
            }
        }
    }

    let deadline = Instant::now() + PROCESS_EXIT_TIMEOUT;
    loop {
        thread::sleep(PROCESS_POLL_INTERVAL);
        let still_running = list_running_processes()
            .map(|set| find_running_riot_processes(&set))
            .unwrap_or_default();

        if still_running.is_empty() {
            return Ok(());
        }

        if Instant::now() >= deadline {
            let names = still_running.join(", ");
            if access_denied {
                return Err(format!(
                    "Could not close {} (Access Denied). It may be running as Administrator—close it manually or run Repugnant as Administrator.",
                    names
                ));
            }
            return Err(format!(
                "Could not close {}. It may be running as Administrator or still shutting down—close it manually and try again.",
                names
            ));
        }
    }
}

/// Saves the live Riot YAML back over the currently active profile to keep rotated tokens fresh.
/// Refuses to overwrite if the live file lacks a persisted session or belongs to another account.
fn backup_active_session(riot_yaml: &Path, skip_alias: Option<&str>) {
    let Ok(live_bytes) = fs::read(riot_yaml) else {
        return;
    };
    if let (Some(current), Ok(profiles_dir)) = (read_active_account(), get_profiles_dir()) {
        if skip_alias != Some(current.as_str()) {
            let Ok(current_profile) = resolve_profile_path(&profiles_dir, &current) else {
                return;
            };
            if current_profile.exists() && should_backup_active_session(&live_bytes, &current_profile) {
                let _ = save_encrypted_bytes(&live_bytes, &current_profile);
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

fn clear_last_blur_destroy() {
    if let Ok(mut guard) = LAST_BLUR_DESTROY.lock() {
        *guard = None;
    }
}

fn was_recently_dismissed_by_blur() -> bool {
    if let Ok(mut guard) = LAST_BLUR_DESTROY.lock() {
        if let Some(at) = guard.take() {
            return at.elapsed() < BLUR_TOGGLE_DEBOUNCE;
        }
    }
    false
}

/// Creates the WebView on demand and destroys it when closed to keep idle RAM minimal.
fn toggle_popup_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
        clear_last_blur_destroy();
        let _ = window.destroy();
        return;
    }

    WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
    clear_last_blur_destroy();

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

enum SwitchOutcome {
    Done(String),
    GameRunning(Vec<String>),
}

fn switch_account_internal(alias: &str, allow_kill_game: bool) -> Result<SwitchOutcome, String> {
    let _guard = SwitchGuard::acquire()?;

    let dir = get_profiles_dir()?;
    let target_profile = resolve_profile_path(&dir, alias)?;
    if !target_profile.exists() {
        return Err(format!("Saved profile '{}' does not exist.", alias));
    }

    // Decrypt and validate BEFORE killing Riot Client so a corrupt profile never closes an active game
    let decrypted_yaml = load_decrypted_profile(&target_profile)?;
    if decrypted_yaml.is_empty() {
        return Err(format!("Saved profile '{}' is empty.", alias));
    }

    let riot_yaml = get_riot_settings_path()?;
    let riot_exe = get_riot_client_exe()?;

    if !allow_kill_game {
        if let Ok(running) = list_running_processes() {
            let games = find_running_games(&running);
            if !games.is_empty() {
                return Ok(SwitchOutcome::GameRunning(games));
            }
        }
    }

    kill_riot_processes()?;
    backup_active_session(&riot_yaml, Some(alias));

    write_atomic(&riot_yaml, &decrypted_yaml)
        .map_err(|e| format!("Failed to swap session file: {}", e))?;

    write_active_account(Some(alias));

    Command::new(&riot_exe)
        .spawn()
        .map_err(|e| format!("Failed to launch Riot Client: {}", e))?;

    Ok(SwitchOutcome::Done(format!("Switched to '{}'", alias)))
}

fn new_login_internal(allow_kill_game: bool) -> Result<SwitchOutcome, String> {
    let _guard = SwitchGuard::acquire()?;

    let riot_yaml = get_riot_settings_path()?;
    let riot_exe = get_riot_client_exe()?;

    if !allow_kill_game {
        if let Ok(running) = list_running_processes() {
            let games = find_running_games(&running);
            if !games.is_empty() {
                return Ok(SwitchOutcome::GameRunning(games));
            }
        }
    }

    kill_riot_processes()?;
    backup_active_session(&riot_yaml, None);

    if riot_yaml.exists() {
        fs::remove_file(&riot_yaml).map_err(|e| format!("Failed to clear session: {}", e))?;
    }

    write_active_account(None);

    Command::new(&riot_exe)
        .spawn()
        .map_err(|e| format!("Failed to launch Riot Client: {}", e))?;

    Ok(SwitchOutcome::Done("Ready for new login".into()))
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
fn save_account(app: AppHandle, alias: String, overwrite: Option<bool>) -> Result<Value, String> {
    let safe_alias = sanitize_alias(&alias)?;
    let dir = get_profiles_dir()?;
    let existing = find_existing_profile_stem(&dir, &safe_alias);

    if let Some(ref existing_alias) = existing {
        if !overwrite.unwrap_or(false) {
            return Ok(json!({
                "status": "exists",
                "alias": safe_alias,
                "existingAlias": existing_alias,
            }));
        }
    }

    let riot_yaml = get_riot_settings_path()?;
    if !riot_yaml.exists() {
        return Err("No active Riot session found. Log in with 'Stay signed in' first.".into());
    }

    let raw = fs::read(&riot_yaml).map_err(|e| format!("Failed to read Riot YAML: {}", e))?;
    let target_path = resolve_profile_path(&dir, &safe_alias)?;
    save_encrypted_bytes(&raw, &target_path)?;

    // Align file casing on NTFS when overwriting an existing profile with different casing
    if let Some(ref existing_alias) = existing {
        if existing_alias != &safe_alias {
            if let Ok(old_path) = resolve_profile_path(&dir, existing_alias) {
                let _ = rename_case_only(&old_path, &target_path);
            }
        }
    }

    let warning = if !has_persisted_session(&raw) {
        Some("No 'Stay signed in' token detected. Make sure 'Stay signed in' was checked in Riot Client.")
    } else {
        None
    };

    write_active_account(Some(&safe_alias));
    refresh_tray_menu(&app);
    Ok(json!({
        "status": "saved",
        "alias": safe_alias,
        "message": format!("Saved encrypted session as '{}'", safe_alias),
        "warning": warning,
    }))
}

#[tauri::command]
async fn switch_account(
    app: AppHandle,
    alias: String,
    force: Option<bool>,
) -> Result<Value, String> {
    let allow_kill_game = force.unwrap_or(false);
    let alias_for_task = alias.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        switch_account_internal(&alias_for_task, allow_kill_game)
    })
    .await
    .map_err(|e| format!("Switch task failed: {}", e))??;

    match outcome {
        SwitchOutcome::GameRunning(games) => Ok(json!({
            "status": "game_running",
            "games": games,
        })),
        SwitchOutcome::Done(message) => {
            refresh_tray_menu(&app);
            Ok(json!({
                "status": "switched",
                "message": message,
            }))
        }
    }
}

#[tauri::command]
async fn new_login(app: AppHandle, force: Option<bool>) -> Result<Value, String> {
    let allow_kill_game = force.unwrap_or(false);
    let outcome = tauri::async_runtime::spawn_blocking(move || new_login_internal(allow_kill_game))
        .await
        .map_err(|e| format!("New login task failed: {}", e))??;

    match outcome {
        SwitchOutcome::GameRunning(games) => Ok(json!({
            "status": "game_running",
            "games": games,
        })),
        SwitchOutcome::Done(message) => {
            refresh_tray_menu(&app);
            Ok(json!({
                "status": "ready",
                "message": message,
            }))
        }
    }
}

#[tauri::command]
fn rename_account(app: AppHandle, old_alias: String, new_alias: String) -> Result<Value, String> {
    let safe_new = sanitize_alias(&new_alias)?;
    let dir = get_profiles_dir()?;
    let old_path = resolve_profile_path(&dir, &old_alias)?;
    let new_path = resolve_profile_path(&dir, &safe_new)?;

    if !old_path.exists() {
        return Err(format!("Profile '{}' not found.", old_alias));
    }

    if old_alias != safe_new {
        if old_alias.eq_ignore_ascii_case(&safe_new) {
            rename_case_only(&old_path, &new_path)?;
        } else {
            if new_path.exists() {
                return Err(format!("A profile named '{}' already exists.", safe_new));
            }
            fs::rename(&old_path, &new_path).map_err(|e| format!("Failed to rename: {}", e))?;
        }
    }

    if read_active_account().as_deref() == Some(&old_alias) {
        write_active_account(Some(&safe_new));
    }

    refresh_tray_menu(&app);
    Ok(json!({
        "alias": safe_new,
        "message": format!("Renamed '{}' to '{}'", old_alias, safe_new),
    }))
}

#[tauri::command]
fn delete_account(app: AppHandle, alias: String) -> Result<String, String> {
    let dir = get_profiles_dir()?;
    let path = resolve_profile_path(&dir, &alias)?;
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

            let mut tray_builder = TrayIconBuilder::with_id(TRAY_ID)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let id = event.id.as_ref();
                    if id == "quit" {
                        app.exit(0);
                    } else if let Some(alias) = id.strip_prefix("switch:") {
                        let alias = alias.to_string();
                        let app_handle = app.clone();
                        thread::spawn(move || {
                            match switch_account_internal(&alias, false) {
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
                    WINDOW_HAS_FOCUSED.store(false, Ordering::SeqCst);
                    if let Ok(mut guard) = LAST_BLUR_DESTROY.lock() {
                        *guard = Some(Instant::now());
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "repugnant_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_alias_rejects_invalid_and_reserved() {
        assert_eq!(sanitize_alias("  Main Account  ").unwrap(), "Main Account");
        assert_eq!(sanitize_alias("Acc... ").unwrap(), "Acc");
        assert!(sanitize_alias("Main/Alt").is_err());
        assert!(sanitize_alias("Main\\Alt").is_err());
        assert!(sanitize_alias("A\0B").is_err());
        assert!(sanitize_alias("   ").is_err());
        assert!(sanitize_alias("///").is_err());
        assert!(sanitize_alias("..").is_err());
        assert!(sanitize_alias("CON").is_err());
        assert!(sanitize_alias("nul.yaml").is_err());
        assert!(sanitize_alias("com1").is_err());
        assert!(sanitize_alias(&"a".repeat(MAX_ALIAS_LEN + 1)).is_err());
    }

    #[test]
    fn resolve_profile_path_blocks_traversal() {
        let dir = make_temp_dir("paths");
        let ok = resolve_profile_path(&dir, "Main Account").unwrap();
        assert_eq!(ok.parent(), Some(dir.as_path()));
        assert!(resolve_profile_path(&dir, "").is_err());
        assert!(resolve_profile_path(&dir, "..").is_err());
        assert!(resolve_profile_path(&dir, "../other").is_err());
        assert!(resolve_profile_path(&dir, "sub\\acc").is_err());
        assert!(resolve_profile_path(&dir, "sub/acc").is_err());
        assert!(resolve_profile_path(&dir, "CON").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dpapi_round_trip_and_corruption_handling() {
        let dir = make_temp_dir("dpapi");
        let profile = dir.join("Main.yaml");
        let yaml = b"riot-login:\n  persist:\n    session:\n      cookies:\n        - name: \"ssid\"\n          value: \"token123\"\n";

        save_encrypted_bytes(yaml, &profile).unwrap();
        let disk = fs::read(&profile).unwrap();
        assert!(disk.starts_with(DPAPI_MAGIC));
        assert_eq!(load_decrypted_profile(&profile).unwrap(), yaml);

        // Corrupted magic-headered file must error instead of returning ciphertext
        let corrupt = dir.join("Corrupt.yaml");
        let mut bad = DPAPI_MAGIC.to_vec();
        bad.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF]);
        fs::write(&corrupt, &bad).unwrap();
        assert!(load_decrypted_profile(&corrupt).is_err());

        // Legacy plaintext YAML stays readable
        let legacy_plain = dir.join("LegacyPlain.yaml");
        fs::write(&legacy_plain, yaml).unwrap();
        assert_eq!(load_decrypted_profile(&legacy_plain).unwrap(), yaml);

        // Corrupt legacy binary (unheadered non-YAML) must error
        let legacy_bad = dir.join("LegacyBad.yaml");
        fs::write(&legacy_bad, [0xFF, 0xFE, 0x00, 0x01, 0x80, 0x99]).unwrap();
        assert!(load_decrypted_profile(&legacy_bad).is_err());

        // Legacy unheadered DPAPI profile still decrypts
        let legacy_dpapi = dir.join("LegacyDpapi.yaml");
        let raw_ct = dpapi_encrypt(yaml).unwrap();
        fs::write(&legacy_dpapi, raw_ct).unwrap();
        assert_eq!(load_decrypted_profile(&legacy_dpapi).unwrap(), yaml);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn yaml_session_detection_and_backup_guard() {
        let dir = make_temp_dir("backup");
        let profile = dir.join("Main.yaml");

        let account_a = br#"
private-settings:
  riot-login:
    persist:
      session:
        cookies:
          - name: "ssid"
            value: "token-a"
          - value: "uuid-a"
            name: 'sub'
"#;
        let account_a_rotated = br#"
private-settings:
  riot-login:
    persist:
      session:
        cookies:
          - name: ssid
            value: token-a-2
          - name: sub
            value: uuid-a
"#;
        let account_b = br#"
private-settings:
  riot-login:
    persist:
      session:
        cookies:
          - name: "ssid"
            value: "token-b"
          - name: "sub"
            value: "uuid-b"
"#;
        let signed_out = br#"
private-settings:
  riot-login:
    persist:
      session:
        cookies: []
"#;
        let only_tdid = br#"
private-settings:
  riot-login:
    persist:
      session:
        cookies:
          - name: "tdid"
            value: "device-id"
"#;
        let empty_ssid = br#"
private-settings:
  riot-login:
    persist:
      session:
        cookies:
          - name: "ssid"
            value: ""
"#;

        assert!(has_persisted_session(account_a));
        assert!(has_persisted_session(account_a_rotated));
        assert!(!has_persisted_session(signed_out));
        assert!(!has_persisted_session(only_tdid));
        assert!(!has_persisted_session(empty_ssid));

        save_encrypted_bytes(account_a, &profile).unwrap();
        assert!(should_backup_active_session(account_a_rotated, &profile));
        assert!(!should_backup_active_session(account_b, &profile));
        assert!(!should_backup_active_session(signed_out, &profile));
        assert!(!should_backup_active_session(only_tdid, &profile));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_only_rename_preserves_content_and_updates_stem() {
        let dir = make_temp_dir("caserename");
        let old_path = dir.join("main.yaml");
        let new_path = dir.join("Main.yaml");
        let data = b"test: value\n";
        fs::write(&old_path, data).unwrap();

        rename_case_only(&old_path, &new_path).unwrap();
        assert_eq!(find_existing_profile_stem(&dir, "main").as_deref(), Some("Main"));
        assert_eq!(fs::read(&new_path).unwrap(), data);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tasklist_parsing_and_vanguard_exclusion() {
        let sample = "\
\"System Idle Process\",\"0\",\"Services\",\"0\",\"8 K\"
\"RiotClientServices.exe\",\"1234\",\"Console\",\"1\",\"120,000 K\"
\"VALORANT-Win64-Shipping.exe\",\"5678\",\"Console\",\"1\",\"2,100,000 K\"
\"vgc.exe\",\"999\",\"Services\",\"0\",\"40,000 K\"
\"vgtray.exe\",\"1001\",\"Console\",\"1\",\"15,000 K\"
";
        let running = parse_tasklist_csv(sample);
        assert!(running.contains("riotclientservices.exe"));
        assert!(running.contains("vgc.exe"));

        let riot = find_running_riot_processes(&running);
        assert!(riot.contains(&"RiotClientServices.exe"));
        assert!(riot.contains(&"VALORANT-Win64-Shipping.exe"));
        assert!(!riot.iter().any(|p| p.eq_ignore_ascii_case("vgc.exe")));
        assert!(!riot.iter().any(|p| p.eq_ignore_ascii_case("vgtray.exe")));

        let games = find_running_games(&running);
        assert_eq!(games, vec!["VALORANT"]);
    }

    #[test]
    fn extract_riot_exe_candidates_orders_and_deduplicates() {
        let json = json!({
            "rc_default": "C:\\Riot\\RiotClientServices.exe",
            "rc_live": "C:\\Riot\\RiotClientServices.exe",
            "rc_beta": "D:\\RiotBeta\\RiotClientServices.exe",
            "rc_esports": "   "
        });
        assert_eq!(
            extract_riot_exe_candidates(&json),
            vec![
                "C:\\Riot\\RiotClientServices.exe".to_string(),
                "D:\\RiotBeta\\RiotClientServices.exe".to_string(),
            ]
        );
    }

    #[test]
    fn switch_guard_blocks_concurrent_acquisition() {
        let guard = SwitchGuard::acquire().unwrap();
        assert!(SwitchGuard::acquire().is_err());
        drop(guard);
        assert!(SwitchGuard::acquire().is_ok());
    }
}