use crate::crypto::write_atomic;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_ALIAS_LEN: usize = 64;
pub const MAX_TAG_LEN: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountMeta {
    pub tag: Option<String>,
    pub auto_launch_game: Option<String>,
    pub last_used: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppConfig {
    pub account_order: Vec<String>,
    pub theme: String,
    pub accounts: HashMap<String, AccountMeta>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            account_order: Vec::new(),
            theme: "system".to_string(),
            accounts: HashMap::new(),
        }
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn is_windows_reserved_name(name: &str) -> bool {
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

pub fn sanitize_alias(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err("Account name cannot be empty.".into());
    }
    if trimmed.chars().count() > MAX_ALIAS_LEN {
        return Err(format!(
            "Account name must be {} characters or fewer.",
            MAX_ALIAS_LEN
        ));
    }
    if trimmed.chars().any(|c| {
        c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(
            "Account name cannot contain \\ / : * ? \" < > | or control characters.".into(),
        );
    }
    if is_windows_reserved_name(trimmed) {
        return Err(format!("'{}' is a reserved Windows name.", trimmed));
    }
    Ok(trimmed.to_string())
}

pub fn sanitize_tag(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_TAG_LEN {
        return Err(format!("Tag must be {} characters or fewer.", MAX_TAG_LEN));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Tag cannot contain control characters.".into());
    }
    Ok(Some(trimmed.to_string()))
}

pub fn sanitize_auto_launch_game(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(text) = raw else {
        return Ok(None);
    };
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "none" => Ok(None),
        "valorant" => Ok(Some("valorant".to_string())),
        "league_of_legends" => Ok(Some("league_of_legends".to_string())),
        other => Err(format!("Unsupported auto-launch game '{}'.", other)),
    }
}

pub fn sanitize_theme(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "system" => Ok("system".to_string()),
        "dark" => Ok("dark".to_string()),
        "light" => Ok("light".to_string()),
        other => Err(format!("Unsupported theme '{}'.", other)),
    }
}

pub fn resolve_profile_path(dir: &Path, alias: &str) -> Result<PathBuf, String> {
    if alias.is_empty()
        || alias == "."
        || alias == ".."
        || alias.chars().any(|c| {
            c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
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

pub fn find_existing_profile_stem(dir: &Path, target_alias: &str) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("yaml")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && stem.eq_ignore_ascii_case(target_alias) {
                    return Some(stem.to_string());
                }
    }
    None
}

pub fn get_app_data_dir() -> Result<PathBuf, String> {
    let app_data = env::var("APPDATA").map_err(|e| e.to_string())?;
    let dir = PathBuf::from(app_data).join("RiotTraySwitcher");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub fn get_profiles_dir() -> Result<PathBuf, String> {
    let dir = get_app_data_dir()?.join("Profiles");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub fn get_config_path() -> Result<PathBuf, String> {
    Ok(get_app_data_dir()?.join("config.json"))
}

pub fn get_active_marker_path() -> Result<PathBuf, String> {
    Ok(get_app_data_dir()?.join("active_account.txt"))
}

pub fn read_active_account() -> Option<String> {
    let name = fs::read_to_string(get_active_marker_path().ok()?)
        .ok()?
        .trim()
        .to_string();
    if name.is_empty() { None } else { Some(name) }
}

pub fn write_active_account(alias: Option<&str>) {
    if let Ok(path) = get_active_marker_path() {
        match alias {
            Some(name) => {
                let _ = write_atomic(&path, name.as_bytes());
            }
            None => {
                let _ = fs::remove_file(path);
            }
        }
    }
}

pub fn load_config_from_path(path: &Path) -> AppConfig {
    let Ok(content) = fs::read_to_string(path) else {
        return AppConfig::default();
    };
    let Ok(value) = serde_json::from_str::<Value>(&content) else {
        return AppConfig::default();
    };

    let account_order = value
        .get("accountOrder")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    let theme = value
        .get("theme")
        .and_then(|v| v.as_str())
        .and_then(|t| sanitize_theme(t).ok())
        .unwrap_or_else(|| "system".to_string());

    let mut accounts = HashMap::new();
    if let Some(obj) = value.get("accounts").and_then(|v| v.as_object()) {
        for (alias, meta_val) in obj {
            let tag = meta_val
                .get("tag")
                .and_then(|v| v.as_str())
                .and_then(|t| sanitize_tag(Some(t)).ok().flatten());
            let auto_launch_game = meta_val
                .get("autoLaunchGame")
                .and_then(|v| v.as_str())
                .and_then(|g| sanitize_auto_launch_game(Some(g)).ok().flatten());
            let last_used = meta_val.get("lastUsed").and_then(|v| v.as_u64());
            accounts.insert(
                alias.clone(),
                AccountMeta {
                    tag,
                    auto_launch_game,
                    last_used,
                },
            );
        }
    }

    AppConfig {
        account_order,
        theme,
        accounts,
    }
}

pub fn save_config_to_path(path: &Path, config: &AppConfig) -> Result<(), String> {
    let mut accounts_map = Map::new();
    let mut keys: Vec<&String> = config.accounts.keys().collect();
    keys.sort();
    for key in keys {
        if let Some(meta) = config.accounts.get(key) {
            accounts_map.insert(
                key.clone(),
                json!({
                    "tag": meta.tag,
                    "autoLaunchGame": meta.auto_launch_game,
                    "lastUsed": meta.last_used,
                }),
            );
        }
    }

    let payload = json!({
        "accountOrder": config.account_order,
        "theme": config.theme,
        "accounts": Value::Object(accounts_map),
    });
    let bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|e| format!("Failed to serialize config: {}", e))?;
    write_atomic(path, &bytes)
}

pub fn load_config() -> AppConfig {
    get_config_path()
        .map(|p| load_config_from_path(&p))
        .unwrap_or_default()
}

pub fn save_config(config: &AppConfig) -> Result<(), String> {
    let path = get_config_path()?;
    save_config_to_path(&path, config)
}

pub fn list_account_names_in_dir(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![];
    };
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

pub fn sort_accounts_by_config(accounts: &mut [String], order: &[String]) {
    accounts.sort_by(|a, b| {
        let idx_a = order.iter().position(|item| item == a);
        let idx_b = order.iter().position(|item| item == b);
        match (idx_a, idx_b) {
            (Some(ia), Some(ib)) => ia.cmp(&ib),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)),
        }
    });
}

pub fn get_ordered_account_names_in_dir(dir: &Path, config: &AppConfig) -> Vec<String> {
    let mut accounts = list_account_names_in_dir(dir);
    sort_accounts_by_config(&mut accounts, &config.account_order);
    accounts
}

pub fn build_account_entries(dir: &Path, config: &AppConfig, active: Option<&str>) -> Vec<Value> {
    get_ordered_account_names_in_dir(dir, config)
        .into_iter()
        .map(|alias| {
            let meta = config.accounts.get(&alias);
            json!({
                "alias": alias,
                "isActive": active == Some(alias.as_str()),
                "tag": meta.and_then(|m| m.tag.clone()),
                "autoLaunchGame": meta.and_then(|m| m.auto_launch_game.clone()),
                "lastUsed": meta.and_then(|m| m.last_used),
            })
        })
        .collect()
}

pub fn sync_config_on_save(config: &mut AppConfig, old_alias: Option<&str>, new_alias: &str) {
    if let Some(old) = old_alias
        && old != new_alias {
            if let Some(meta) = config.accounts.remove(old) {
                config.accounts.insert(new_alias.to_string(), meta);
            }
            for item in &mut config.account_order {
                if item == old {
                    *item = new_alias.to_string();
                }
            }
        }
    if !config.account_order.iter().any(|item| item == new_alias) {
        config.account_order.push(new_alias.to_string());
    }
    let meta = config.accounts.entry(new_alias.to_string()).or_default();
    meta.last_used = Some(now_unix_secs());
}

pub fn sync_config_on_rename(config: &mut AppConfig, old_alias: &str, new_alias: &str) {
    if old_alias == new_alias {
        return;
    }
    if let Some(meta) = config.accounts.remove(old_alias) {
        config.accounts.insert(new_alias.to_string(), meta);
    }
    for item in &mut config.account_order {
        if item == old_alias {
            *item = new_alias.to_string();
        }
    }
}

pub fn sync_config_on_delete(config: &mut AppConfig, alias: &str) {
    config.accounts.remove(alias);
    config.account_order.retain(|item| item != alias);
}

pub fn touch_last_used(alias: &str) {
    let mut config = load_config();
    let meta = config.accounts.entry(alias.to_string()).or_default();
    meta.last_used = Some(now_unix_secs());
    let _ = save_config(&config);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "repugnant_profiles_{}_{}_{}",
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
    fn sanitize_helpers_validate_values() {
        assert_eq!(sanitize_tag(Some("  Main  ")).unwrap(), Some("Main".into()));
        assert_eq!(sanitize_tag(Some("   ")).unwrap(), None);
        assert!(sanitize_tag(Some(&"x".repeat(MAX_TAG_LEN + 1))).is_err());
        assert!(sanitize_tag(Some("bad\ntag")).is_err());

        assert_eq!(sanitize_auto_launch_game(None).unwrap(), None);
        assert_eq!(sanitize_auto_launch_game(Some("none")).unwrap(), None);
        assert_eq!(
            sanitize_auto_launch_game(Some("valorant")).unwrap(),
            Some("valorant".into())
        );
        assert_eq!(
            sanitize_auto_launch_game(Some("league_of_legends")).unwrap(),
            Some("league_of_legends".into())
        );
        assert!(sanitize_auto_launch_game(Some("unknown")).is_err());

        assert_eq!(sanitize_theme("dark").unwrap(), "dark");
        assert_eq!(sanitize_theme("SYSTEM").unwrap(), "system");
        assert!(sanitize_theme("neon").is_err());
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
    fn config_ordering_rename_delete_and_metadata() {
        let dir = make_temp_dir("config");
        let cfg_path = dir.join("config.json");
        let profiles_dir = dir.join("Profiles");
        fs::create_dir_all(&profiles_dir).unwrap();
        fs::write(profiles_dir.join("Alpha.yaml"), b"a: 1").unwrap();
        fs::write(profiles_dir.join("Beta.yaml"), b"b: 2").unwrap();
        fs::write(profiles_dir.join("Gamma.yaml"), b"c: 3").unwrap();

        let mut cfg = AppConfig {
            account_order: vec!["Gamma".into(), "Alpha".into()],
            theme: "dark".into(),
            accounts: HashMap::new(),
        };
        cfg.accounts.insert(
            "Gamma".into(),
            AccountMeta {
                tag: Some("Ranked".into()),
                auto_launch_game: Some("valorant".into()),
                last_used: Some(12345),
            },
        );
        save_config_to_path(&cfg_path, &cfg).unwrap();

        let mut loaded = load_config_from_path(&cfg_path);
        assert_eq!(loaded.theme, "dark");
        assert_eq!(
            get_ordered_account_names_in_dir(&profiles_dir, &loaded),
            vec!["Gamma", "Alpha", "Beta"]
        );

        sync_config_on_rename(&mut loaded, "Gamma", "Main");
        assert_eq!(loaded.account_order, vec!["Main", "Alpha"]);
        assert_eq!(
            loaded.accounts.get("Main").and_then(|m| m.tag.as_deref()),
            Some("Ranked")
        );

        sync_config_on_delete(&mut loaded, "Alpha");
        assert_eq!(loaded.account_order, vec!["Main"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
