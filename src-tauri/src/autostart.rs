use std::env;
use std::ptr;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Repugnant";

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn format_run_command(exe_path: &str) -> String {
    format!("\"{}\"", exe_path.trim().trim_matches('"'))
}

fn open_run_key(access: u32) -> Result<HKEY, u32> {
    let subkey = to_wide(RUN_SUBKEY);
    let mut hkey: HKEY = ptr::null_mut();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, access, &mut hkey) };
    if status == ERROR_SUCCESS {
        Ok(hkey)
    } else {
        Err(status)
    }
}

fn read_autostart_value() -> Option<String> {
    let hkey = open_run_key(KEY_QUERY_VALUE).ok()?;
    let name = to_wide(VALUE_NAME);
    let mut val_type: u32 = 0;
    let mut size_bytes: u32 = 0;

    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name.as_ptr(),
            ptr::null_mut(),
            &mut val_type,
            ptr::null_mut(),
            &mut size_bytes,
        )
    };
    if status != ERROR_SUCCESS || val_type != REG_SZ || size_bytes == 0 {
        unsafe { RegCloseKey(hkey) };
        return None;
    }

    let mut buf = vec![0u16; (size_bytes as usize).div_ceil(2)];
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name.as_ptr(),
            ptr::null_mut(),
            &mut val_type,
            buf.as_mut_ptr() as *mut u8,
            &mut size_bytes,
        )
    };
    unsafe { RegCloseKey(hkey) };

    if status != ERROR_SUCCESS {
        return None;
    }

    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let value = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    if value.is_empty() { None } else { Some(value) }
}

pub fn is_autostart_enabled() -> bool {
    read_autostart_value().is_some()
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let access = if enabled {
        KEY_SET_VALUE
    } else {
        KEY_SET_VALUE | KEY_QUERY_VALUE
    };
    let hkey = open_run_key(access)
        .map_err(|code| format!("Failed to open Windows startup registry key (code {}).", code))?;
    let name = to_wide(VALUE_NAME);

    let result = if enabled {
        let exe = env::current_exe()
            .map_err(|e| format!("Failed to determine executable path: {}", e))?;
        let command = format_run_command(&exe.to_string_lossy());
        let data = to_wide(&command);
        let byte_len = u32::try_from(data.len() * 2)
            .map_err(|_| "Executable path is too long.".to_string())?;
        let status = unsafe {
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                byte_len,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!(
                "Failed to enable Start with Windows (code {}).",
                status
            ))
        }
    } else {
        let status = unsafe { RegDeleteValueW(hkey, name.as_ptr()) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "Failed to disable Start with Windows (code {}).",
                status
            ))
        }
    };

    unsafe { RegCloseKey(hkey) };
    result
}

/// Keeps the registered startup path fresh after upgrades/moves (release builds only).
#[cfg(not(debug_assertions))]
pub fn sync_autostart_path_if_enabled() {
    let Some(existing) = read_autostart_value() else {
        return;
    };
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let expected = format_run_command(&exe.to_string_lossy());
    if !existing.eq_ignore_ascii_case(&expected) {
        let _ = set_autostart(true);
    }
}

#[cfg(debug_assertions)]
pub fn sync_autostart_path_if_enabled() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_run_command_quotes_cleanly() {
        assert_eq!(
            format_run_command(r"C:\Program Files\Repugnant\repugnant.exe"),
            r#""C:\Program Files\Repugnant\repugnant.exe""#
        );
        assert_eq!(
            format_run_command(r#""C:\Repugnant\repugnant.exe""#),
            r#""C:\Repugnant\repugnant.exe""#
        );
    }
}
