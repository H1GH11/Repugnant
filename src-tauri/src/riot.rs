use crate::crypto::{load_decrypted_profile, save_encrypted_bytes, write_atomic};
use crate::profiles::{
    get_profiles_dir, load_config, read_active_account, resolve_profile_path, touch_last_used,
    write_active_account,
};
use serde_json::Value;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

// Prevents black console windows from flashing when running taskkill / tasklist
pub const CREATE_NO_WINDOW: u32 = 0x08000000;
const PROCESS_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(150);

// Intentionally excludes vgc.exe / vgtray.exe (Vanguard) so a PC reboot is never required
pub const RIOT_PROCESSES: [&str; 9] = [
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

pub const GAME_PROCESSES: [(&str, &str); 3] = [
    ("VALORANT-Win64-Shipping.exe", "VALORANT"),
    ("League of Legends.exe", "League of Legends"),
    ("LeagueClient.exe", "League Client"),
];

struct UnsavedCheckCache {
    mtime: Option<SystemTime>,
    len: u64,
    has_session: bool,
}

// Prevents overlapping switch / new-login operations from racing on Riot files
static SWITCH_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
// Avoids re-reading & parsing RiotGamesPrivateSettings.yaml on every popup open
static UNSAVED_CHECK_CACHE: Mutex<Option<UnsavedCheckCache>> = Mutex::new(None);

pub struct SwitchGuard;

impl SwitchGuard {
    pub fn acquire() -> Result<Self, String> {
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

pub enum SwitchOutcome {
    Done(String),
    GameRunning(Vec<String>),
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
        if let Some(n) = name.take()
            && !n.is_empty() {
                out.push((n, value.take().unwrap_or_default()));
                return;
            }
        value.take();
    };

    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches([' ', '\t']).len();

        if let Some(p_ind) = persist_indent
            && indent <= p_ind {
                flush_cookie(&mut cur_name, &mut cur_value, &mut cookies);
                persist_indent = None;
                cookies_indent = None;
                item_indent = None;
            }

        if let Some(c_ind) = cookies_indent
            && (indent < c_ind || (indent == c_ind && !trimmed.starts_with('-'))) {
                flush_cookie(&mut cur_name, &mut cur_value, &mut cookies);
                cookies_indent = None;
                item_indent = None;
            }

        if persist_indent.is_none() {
            if let Some(rest) = trimmed.strip_prefix("persist:")
                && rest.trim().is_empty() {
                    persist_indent = Some(indent);
                }
            continue;
        }

        if cookies_indent.is_none() {
            if let Some(rest) = trimmed.strip_prefix("cookies:")
                && rest.trim().is_empty() {
                    cookies_indent = Some(indent);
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

        if item_indent.is_some()
            && let Some((key, val)) = kv_line.split_once(':') {
                match key.trim() {
                    "name" => cur_name = Some(unquote_yaml_scalar(val).to_string()),
                    "value" => cur_value = Some(unquote_yaml_scalar(val).to_string()),
                    _ => {}
                }
            }
    }

    flush_cookie(&mut cur_name, &mut cur_value, &mut cookies);
    cookies
}

pub fn extract_cookie_value(yaml: &str, cookie_name: &str) -> Option<String> {
    parse_persist_cookies(yaml)
        .into_iter()
        .find(|(name, value)| name == cookie_name && !value.is_empty())
        .map(|(_, value)| value)
}

pub fn has_persisted_session(yaml_bytes: &[u8]) -> bool {
    if yaml_bytes.is_empty() || yaml_bytes.contains(&0) {
        return false;
    }
    let Ok(yaml) = std::str::from_utf8(yaml_bytes) else {
        return false;
    };
    extract_cookie_value(yaml, "ssid").is_some()
}

pub fn should_backup_active_session(new_bytes: &[u8], existing_profile: &Path) -> bool {
    if !has_persisted_session(new_bytes) {
        return false;
    }
    let Ok(old_bytes) = load_decrypted_profile(existing_profile) else {
        return false;
    };
    if let (Ok(old_yaml), Ok(new_yaml)) = (
        std::str::from_utf8(&old_bytes),
        std::str::from_utf8(new_bytes),
    )
        && let (Some(old_sub), Some(new_sub)) = (
            extract_cookie_value(old_yaml, "sub"),
            extract_cookie_value(new_yaml, "sub"),
        )
            && old_sub != new_sub {
                return false;
            }
    true
}

pub fn get_riot_settings_path() -> Result<PathBuf, String> {
    let local_app_data = env::var("LOCALAPPDATA").map_err(|e| e.to_string())?;
    Ok(PathBuf::from(local_app_data)
        .join("Riot Games")
        .join("Riot Client")
        .join("Data")
        .join("RiotGamesPrivateSettings.yaml"))
}

pub fn has_unsaved_riot_session() -> bool {
    if read_active_account().is_some() {
        return false;
    }
    let Ok(path) = get_riot_settings_path() else {
        return false;
    };
    let Ok(meta) = fs::metadata(&path) else {
        if let Ok(mut guard) = UNSAVED_CHECK_CACHE.lock() {
            *guard = None;
        }
        return false;
    };

    let mtime = meta.modified().ok();
    let len = meta.len();

    if let Ok(guard) = UNSAVED_CHECK_CACHE.lock()
        && let Some(ref cached) = *guard
        && cached.mtime == mtime
        && cached.len == len
    {
        return cached.has_session;
    }

    let Ok(bytes) = fs::read(&path) else {
        return false;
    };
    let has_session = has_persisted_session(&bytes);
    if let Ok(mut guard) = UNSAVED_CHECK_CACHE.lock() {
        *guard = Some(UnsavedCheckCache {
            mtime,
            len,
            has_session,
        });
    }
    has_session
}

// --- Riot Client Path & Process Management ---

pub fn extract_riot_exe_candidates(json: &Value) -> Vec<String> {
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

pub fn get_riot_client_exe() -> Result<String, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(program_data) = env::var("PROGRAMDATA") {
        let installs_path = PathBuf::from(program_data)
            .join("Riot Games")
            .join("RiotClientInstalls.json");
        if let Ok(content) = fs::read_to_string(&installs_path)
            && let Ok(json) = serde_json::from_str::<Value>(&content) {
                for path in extract_riot_exe_candidates(&json) {
                    candidates.push(PathBuf::from(path));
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

pub fn build_launch_args(auto_launch_game: Option<&str>) -> Vec<&'static str> {
    match auto_launch_game {
        Some("valorant") => vec![
            "--launch-product=valorant",
            "--launch-patchline=live",
            "--allow-direct-launch",
        ],
        Some("league_of_legends") => vec![
            "--launch-product=league_of_legends",
            "--launch-patchline=live",
            "--allow-direct-launch",
        ],
        _ => vec![],
    }
}

fn spawn_riot_client(riot_exe: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(riot_exe);
    if let Some(parent) = Path::new(riot_exe).parent() {
        cmd.current_dir(parent);
    }
    cmd.args(args);
    cmd.spawn()
        .map_err(|e| format!("Failed to launch Riot Client: {}", e))?;
    Ok(())
}

pub fn parse_tasklist_csv(output: &str) -> HashSet<String> {
    let mut running = HashSet::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('"')
            && let Some(end_quote) = rest.find('"') {
                let name = &rest[..end_quote];
                if !name.is_empty() {
                    running.insert(name.to_ascii_lowercase());
                }
            }
    }
    running
}

pub fn list_running_processes() -> Result<HashSet<String>, String> {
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

pub fn find_running_games(running: &HashSet<String>) -> Vec<String> {
    let mut games = Vec::new();
    for (exe, label) in GAME_PROCESSES {
        if running.contains(&exe.to_ascii_lowercase()) && !games.iter().any(|g| g == label) {
            games.push(label.to_string());
        }
    }
    games
}

pub fn find_running_riot_processes(running: &HashSet<String>) -> Vec<&'static str> {
    RIOT_PROCESSES
        .into_iter()
        .filter(|name| running.contains(&name.to_ascii_lowercase()))
        .collect()
}

pub fn kill_riot_processes() -> Result<(), String> {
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
            && !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
                if stderr.contains("access") || stderr.contains("denied") {
                    access_denied = true;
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
pub fn backup_active_session(riot_yaml: &Path, skip_alias: Option<&str>) {
    let Ok(live_bytes) = fs::read(riot_yaml) else {
        return;
    };
    if let (Some(current), Ok(profiles_dir)) = (read_active_account(), get_profiles_dir())
        && skip_alias != Some(current.as_str()) {
            let Ok(current_profile) = resolve_profile_path(&profiles_dir, &current) else {
                return;
            };
            if current_profile.exists() && should_backup_active_session(&live_bytes, &current_profile)
            {
                let _ = save_encrypted_bytes(&live_bytes, &current_profile);
            }
        }
}

pub fn switch_account_internal(alias: &str, allow_kill_game: bool) -> Result<SwitchOutcome, String> {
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

    if !allow_kill_game
        && let Ok(running) = list_running_processes() {
            let games = find_running_games(&running);
            if !games.is_empty() {
                return Ok(SwitchOutcome::GameRunning(games));
            }
        }

    kill_riot_processes()?;
    backup_active_session(&riot_yaml, Some(alias));

    write_atomic(&riot_yaml, &decrypted_yaml)
        .map_err(|e| format!("Failed to swap session file: {}", e))?;

    write_active_account(Some(alias));
    touch_last_used(alias);

    let config = load_config();
    let auto_launch = config
        .accounts
        .get(alias)
        .and_then(|m| m.auto_launch_game.as_deref());
    let args = build_launch_args(auto_launch);
    spawn_riot_client(&riot_exe, &args)?;

    Ok(SwitchOutcome::Done(format!("Switched to '{}'", alias)))
}

pub fn new_login_internal(allow_kill_game: bool) -> Result<SwitchOutcome, String> {
    let _guard = SwitchGuard::acquire()?;

    let riot_yaml = get_riot_settings_path()?;
    let riot_exe = get_riot_client_exe()?;

    if !allow_kill_game
        && let Ok(running) = list_running_processes() {
            let games = find_running_games(&running);
            if !games.is_empty() {
                return Ok(SwitchOutcome::GameRunning(games));
            }
        }

    kill_riot_processes()?;
    backup_active_session(&riot_yaml, None);

    if riot_yaml.exists() {
        fs::remove_file(&riot_yaml).map_err(|e| format!("Failed to clear session: {}", e))?;
    }

    write_active_account(None);
    spawn_riot_client(&riot_exe, &[])?;

    Ok(SwitchOutcome::Done("Ready for new login".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "repugnant_riot_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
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
    fn build_launch_args_maps_supported_games() {
        assert!(build_launch_args(None).is_empty());
        assert_eq!(
            build_launch_args(Some("valorant")),
            vec![
                "--launch-product=valorant",
                "--launch-patchline=live",
                "--allow-direct-launch",
            ]
        );
        assert_eq!(
            build_launch_args(Some("league_of_legends")),
            vec![
                "--launch-product=league_of_legends",
                "--launch-patchline=live",
                "--allow-direct-launch",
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
