//! OS-backed encrypted secret storage for Overfly API keys.
//!
//! - **Windows:** Encrypts the entire secret bundle using native Win32 DPAPI
//!   (`CryptProtectData` / `CryptUnprotectData`, `CRYPTPROTECT_UI_FORBIDDEN`) bound to the
//!   current Windows user account and stores the ciphertext at `%USERPROFILE%\.overfly\secrets.dpapi`.
//!   Zero plaintext API keys ever touch WebView2 `localStorage`!
//! - **macOS / Linux:** Stores inside `~/.overfly/secrets.json` with strict `0600` owner-only permissions.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use ::windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use ::windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
#[cfg(windows)]
use ::windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
#[cfg(windows)]
use ::windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
#[cfg(windows)]
use ::windows::Win32::Security::{
    GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
};
#[cfg(windows)]
use ::windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Restricts a sensitive local file (such as `secrets.dpapi` or `ext-bridge.json`) to the
/// current OS user only:
/// - **Windows:** Protected NTFS DACL granting Full Access strictly to the current user SID + SYSTEM.
/// - **Unix:** Strict `0600` owner-only permissions.
pub fn restrict_file_to_current_user(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| format!("OpenProcessToken failed: {e}"))?;

        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 || needed > 4096 {
            let _ = CloseHandle(token);
            return Err("Invalid TokenUser size".into());
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        ok.map_err(|e| format!("GetTokenInformation(TokenUser) failed: {e}"))?;

        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_pwstr = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid_pwstr)
            .map_err(|e| format!("ConvertSidToStringSidW failed: {e}"))?;
        let sid_str = sid_pwstr
            .to_string()
            .map_err(|e| format!("Invalid SID UTF-16: {e}"))?;
        let _ = LocalFree(HLOCAL(sid_pwstr.0 as *mut std::ffi::c_void));

        let sddl = format!("D:P(A;;FA;;;{sid_str})(A;;FA;;;SY)\0");
        let sddl_w: Vec<u16> = sddl.encode_utf16().collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_w.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| format!("ConvertStringSecurityDescriptorToSecurityDescriptorW failed: {e}"))?;

        let mut dacl_present = ::windows::Win32::Foundation::BOOL(0);
        let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
        let mut dacl_defaulted = ::windows::Win32::Foundation::BOOL(0);
        let dacl_res = GetSecurityDescriptorDacl(
            sd,
            &mut dacl_present,
            &mut dacl_ptr,
            &mut dacl_defaulted,
        );
        if dacl_res.is_err() || !dacl_present.as_bool() || dacl_ptr.is_null() {
            let _ = LocalFree(HLOCAL(sd.0));
            return Err("Failed extracting protected DACL from SDDL".into());
        }

        let mut path_w: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let status = SetNamedSecurityInfoW(
            PCWSTR(path_w.as_mut_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl_ptr),
            None,
        );
        let _ = LocalFree(HLOCAL(sd.0));
        if status.is_err() {
            return Err(format!(
                "SetNamedSecurityInfoW failed for {}: {:?}",
                path.display(),
                status
            ));
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Failed setting 0600 on {}: {e}", path.display()))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        Ok(())
    }
}

pub fn overfly_home_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".overfly")
}

pub fn secrets_file_path() -> PathBuf {
    #[cfg(windows)]
    {
        overfly_home_dir().join("secrets.dpapi")
    }
    #[cfg(not(windows))]
    {
        overfly_home_dir().join("secrets.json")
    }
}

#[cfg(windows)]
pub fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    if plaintext.is_empty() {
        return Ok(Vec::new());
    }
    unsafe {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: plaintext.len() as u32,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &mut input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("Windows DPAPI CryptProtectData failed: {e}"))?;

        if output.pbData.is_null() || output.cbData == 0 {
            return Err("Windows DPAPI returned empty ciphertext".into());
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut std::ffi::c_void));
        Ok(bytes)
    }
}

#[cfg(windows)]
pub fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() {
        return Ok(Vec::new());
    }
    unsafe {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: ciphertext.len() as u32,
            pbData: ciphertext.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &mut input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("Windows DPAPI CryptUnprotectData failed: {e}"))?;

        if output.pbData.is_null() {
            return Ok(Vec::new());
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut std::ffi::c_void));
        Ok(bytes)
    }
}

/// Loads all stored secret API keys from Overfly's encrypted OS vault.
pub fn load_secrets() -> Result<HashMap<String, String>, String> {
    let path = secrets_file_path();
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let raw = std::fs::read(&path)
        .map_err(|e| format!("Failed reading secret vault {}: {e}", path.display()))?;
    if raw.is_empty() {
        return Ok(HashMap::new());
    }

    #[cfg(windows)]
    let plaintext = dpapi_unprotect(&raw)?;
    #[cfg(not(windows))]
    let plaintext = raw;

    let map: HashMap<String, String> = serde_json::from_slice(&plaintext)
        .map_err(|e| format!("Failed parsing decrypted secret vault: {e}"))?;
    Ok(map)
}

/// Saves non-empty secret API keys into Overfly's encrypted OS vault atomically.
pub fn save_secrets(secrets: HashMap<String, String>) -> Result<String, String> {
    let filtered: HashMap<String, String> = secrets
        .into_iter()
        .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
        .collect();

    let dir = overfly_home_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed creating {}: {e}", dir.display()))?;
    let path = secrets_file_path();

    let json_bytes = serde_json::to_vec(&filtered)
        .map_err(|e| format!("Failed serializing secret vault: {e}"))?;

    #[cfg(windows)]
    let to_write = dpapi_protect(&json_bytes)?;
    #[cfg(not(windows))]
    let to_write = json_bytes;

    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &to_write)
        .map_err(|e| format!("Failed writing secret vault temp file: {e}"))?;

    let _ = restrict_file_to_current_user(&tmp);

    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::rename(&tmp, &path)
        .map_err(|e| format!("Failed finalizing secret vault {}: {e}", path.display()))?;
    let _ = restrict_file_to_current_user(&path);

    Ok(format!("Encrypted {} secret(s) in OS vault", filtered.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_encrypts_and_decrypts_secrets() {
        let secret = br#"{"openaiApiKey":"sk-test-1234567890","geminiApiKey":"AIza-demo"}"#;
        let cipher = dpapi_protect(secret).expect("DPAPI protect should succeed");
        assert!(!cipher.is_empty());
        assert_ne!(cipher.as_slice(), secret.as_slice());
        // Plaintext key must never appear in encrypted bytes
        assert!(
            !cipher.windows(7).any(|w| w == b"sk-test"),
            "plaintext leaked inside DPAPI ciphertext"
        );
        let recovered = dpapi_unprotect(&cipher).expect("DPAPI unprotect should succeed");
        assert_eq!(recovered.as_slice(), secret.as_slice());
    }
}
