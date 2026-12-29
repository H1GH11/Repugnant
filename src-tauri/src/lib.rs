mod autostart;
mod crypto;
mod profiles;
mod riot;
mod tray;

use crypto::{rename_case_only, save_encrypted_bytes};
use profiles::{
    build_account_entries, find_existing_profile_stem, get_profiles_dir, load_config,
    read_active_account, resolve_profile_path, sanitize_alias, sanitize_auto_launch_game,
    sanitize_tag, sanitize_theme, save_config, sync_config_on_delete, sync_config_on_rename,
    sync_config_on_save, write_active_account,
};
use riot::{
    get_riot_settings_path, has_persisted_session, has_unsaved_riot_session, new_login_internal,
    switch_account_internal, SwitchOutcome,
};
use serde_json::{json, Value};
use std::fs;
use tauri::{AppHandle, Manager, RunEvent, WindowEvent};
use tray::{
    handle_window_blur, hide_popup_window, mark_window_focused, refresh_tray_menu, setup_tray,
    toggle_popup_window,
};

// --- Shared State Builder ---

pub fn build_state_value() -> Result<Value, String> {
    let dir = get_profiles_dir()?;
    let config = load_config();
    let active = read_active_account();
    let accounts = build_account_entries(&dir, &config, active.as_deref());
    Ok(json!({
        "accounts": accounts,
        "activeAccount": active,
        "theme": config.theme,
        "accountOrder": config.account_order,
        "hasUnsavedSession": has_unsaved_riot_session(),
    }))
}

// --- Tauri Commands ---

#[tauri::command]
fn get_state() -> Result<Value, String> {
    build_state_value()
}

#[tauri::command]
fn save_account(app: AppHandle, alias: String, overwrite: Option<bool>) -> Result<Value, String> {
    let safe_alias = sanitize_alias(&alias)?;
    let dir = get_profiles_dir()?;
    let existing = find_existing_profile_stem(&dir, &safe_alias);

    if let Some(ref existing_alias) = existing
        && !overwrite.unwrap_or(false) {
            return Ok(json!({
                "status": "exists",
                "alias": safe_alias,
                "existingAlias": existing_alias,
            }));
        }

    let riot_yaml = get_riot_settings_path()?;
    if !riot_yaml.exists() {
        return Err("No active Riot session found. Log in with 'Stay signed in' first.".into());
    }

    let raw = fs::read(&riot_yaml).map_err(|e| format!("Failed to read Riot YAML: {}", e))?;
    let target_path = resolve_profile_path(&dir, &safe_alias)?;
    save_encrypted_bytes(&raw, &target_path)?;

    // Align file casing on NTFS when overwriting an existing profile with different casing
    if let Some(ref existing_alias) = existing
        && existing_alias != &safe_alias
            && let Ok(old_path) = resolve_profile_path(&dir, existing_alias) {
                let _ = rename_case_only(&old_path, &target_path);
            }

    let mut config = load_config();
    sync_config_on_save(&mut config, existing.as_deref(), &safe_alias);
    let _ = save_config(&config);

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
fn update_account(
    app: AppHandle,
    old_alias: String,
    new_alias: String,
    tag: Option<String>,
    auto_launch_game: Option<String>,
) -> Result<Value, String> {
    let safe_new = sanitize_alias(&new_alias)?;
    let safe_tag = sanitize_tag(tag.as_deref())?;
    let safe_game = sanitize_auto_launch_game(auto_launch_game.as_deref())?;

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

    if read_active_account().as_deref() == Some(&old_alias) && old_alias != safe_new {
        write_active_account(Some(&safe_new));
    }

    let mut config = load_config();
    sync_config_on_rename(&mut config, &old_alias, &safe_new);
    let meta = config.accounts.entry(safe_new.clone()).or_default();
    meta.tag = safe_tag;
    meta.auto_launch_game = safe_game;
    save_config(&config)?;

    refresh_tray_menu(&app);
    Ok(json!({
        "alias": safe_new,
        "message": if old_alias == safe_new {
            format!("Updated '{}'", safe_new)
        } else {
            format!("Renamed '{}' to '{}'", old_alias, safe_new)
        },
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

    let mut config = load_config();
    sync_config_on_delete(&mut config, &alias);
    let _ = save_config(&config);

    refresh_tray_menu(&app);
    Ok(format!("Deleted '{}'", alias))
}

#[tauri::command]
fn set_account_order(app: AppHandle, order: Vec<String>) -> Result<(), String> {
    let mut config = load_config();
    let mut cleaned = Vec::new();
    for item in order {
        if !cleaned.contains(&item) {
            cleaned.push(item);
        }
    }
    config.account_order = cleaned;
    save_config(&config)?;
    refresh_tray_menu(&app);
    Ok(())
}

#[tauri::command]
fn set_theme(theme: String) -> Result<String, String> {
    let safe_theme = sanitize_theme(&theme)?;
    let mut config = load_config();
    config.theme = safe_theme.clone();
    save_config(&config)?;
    Ok(safe_theme)
}

#[tauri::command]
fn close_popup(app: AppHandle) {
    hide_popup_window(&app);
}

#[tauri::command]
fn open_profiles_folder() -> Result<(), String> {
    tray::open_profiles_folder()
}

// --- App Entry Point ---

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            toggle_popup_window(app);
        }))
        .plugin(tauri_plugin_positioner::init())
        .setup(|app| {
            setup_tray(app)?;
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                hide_popup_window(window.app_handle());
            }
            WindowEvent::Focused(true) => {
                mark_window_focused();
            }
            WindowEvent::Focused(false) => {
                handle_window_blur(window);
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_account,
            switch_account,
            new_login,
            update_account,
            delete_account,
            set_account_order,
            set_theme,
            close_popup,
            open_profiles_folder
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    // Keep tray process alive when the popup window is destroyed
    app.run(|_app_handle, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event
            && code.is_none() {
                api.prevent_exit();
            }
    });
}
