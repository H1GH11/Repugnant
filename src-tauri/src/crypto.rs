use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB,
};

pub const DPAPI_MAGIC: &[u8] = b"RPGNT1\0";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn dpapi_encrypt(data: &[u8]) -> Result<Vec<u8>, String> {
    let len = u32::try_from(data.len()).map_err(|_| "Data too large to encrypt.".to_string())?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &in_blob,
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

pub fn dpapi_decrypt(data: &[u8]) -> Result<Vec<u8>, String> {
    let len = u32::try_from(data.len()).map_err(|_| "Data too large to decrypt.".to_string())?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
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

pub fn write_atomic(target: &Path, data: &[u8]) -> Result<(), String> {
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

pub fn rename_case_only(old_path: &Path, new_path: &Path) -> Result<(), String> {
    let tmp_path = unique_temp_path(old_path)?;
    fs::rename(old_path, &tmp_path).map_err(|e| format!("Failed to rename: {}", e))?;
    if let Err(e) = fs::rename(&tmp_path, new_path) {
        let _ = fs::rename(&tmp_path, old_path);
        return Err(format!("Failed to rename: {}", e));
    }
    Ok(())
}

pub fn looks_like_plaintext_yaml(bytes: &[u8]) -> bool {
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

pub fn save_encrypted_bytes(raw: &[u8], target_profile: &Path) -> Result<(), String> {
    let encrypted = dpapi_encrypt(raw)?;
    let mut payload = Vec::with_capacity(DPAPI_MAGIC.len() + encrypted.len());
    payload.extend_from_slice(DPAPI_MAGIC);
    payload.extend_from_slice(&encrypted);
    write_atomic(target_profile, &payload)
}

pub fn load_decrypted_profile(profile_path: &Path) -> Result<Vec<u8>, String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "repugnant_crypto_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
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
    fn case_only_rename_preserves_content_and_updates_stem() {
        let dir = make_temp_dir("caserename");
        let old_path = dir.join("main.yaml");
        let new_path = dir.join("Main.yaml");
        let data = b"test: value\n";
        fs::write(&old_path, data).unwrap();

        rename_case_only(&old_path, &new_path).unwrap();
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.path().file_stem().and_then(|s| s.to_str()).map(String::from))
            .collect();
        assert_eq!(entries, vec!["Main"]);
        assert_eq!(fs::read(&new_path).unwrap(), data);

        let _ = fs::remove_dir_all(&dir);
    }
}
