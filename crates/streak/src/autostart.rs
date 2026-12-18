//! Start-with-Windows via the HKCU Run key (only the "Streak" value is touched).

use anyhow::{Context, Result};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{HSTRING, w};

const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: windows::core::PCWSTR = w!("Streak");

fn command() -> Result<String> {
    let exe = std::env::current_exe().context("current_exe")?;
    Ok(format!("\"{}\" --autostart", exe.display()))
}

fn open(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Result<HKEY> {
    let mut key = HKEY::default();
    // SAFETY: valid out pointer and static strings.
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, access, &mut key) };
    if r != ERROR_SUCCESS {
        anyhow::bail!("RegOpenKeyExW failed: {r:?}");
    }
    Ok(key)
}

/// Current value of the Run entry, if present.
pub fn current() -> Option<String> {
    let key = open(KEY_READ).ok()?;
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: buffer and size describe the same allocation.
    let r = unsafe {
        RegQueryValueExW(
            key,
            VALUE,
            None,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    // SAFETY: key was opened above.
    unsafe {
        let _ = RegCloseKey(key);
    }
    if r != ERROR_SUCCESS {
        return None;
    }
    let n = (size as usize / 2).min(buf.len());
    Some(
        String::from_utf16_lossy(&buf[..n])
            .trim_end_matches('\0')
            .to_string(),
    )
}

/// Writes or removes the Run entry. Only changes the registry when it differs.
pub fn set(enabled: bool) -> Result<()> {
    // Side-by-side test runs must not touch the user's real Run value.
    if std::env::var_os("STREAK_DEBUG_MULTI").is_some() {
        return Ok(());
    }
    let cur = current();
    if enabled {
        let cmd = command()?;
        if cur.as_deref() == Some(cmd.as_str()) {
            return Ok(());
        }
        let key = open(KEY_SET_VALUE)?;
        let h = HSTRING::from(cmd.as_str());
        let bytes: Vec<u16> = h.to_string().encode_utf16().collect();
        let mut data: Vec<u8> = bytes.iter().flat_map(|c| c.to_le_bytes()).collect();
        data.extend_from_slice(&[0, 0]);
        // SAFETY: data is a NUL-terminated UTF-16 string.
        let r = unsafe { RegSetValueExW(key, VALUE, None, REG_SZ, Some(&data)) };
        // SAFETY: key was opened above.
        unsafe {
            let _ = RegCloseKey(key);
        }
        if r != ERROR_SUCCESS {
            anyhow::bail!("RegSetValueExW failed: {r:?}");
        }
        tracing::info!("autostart enabled");
    } else if cur.is_some() {
        let key = open(KEY_SET_VALUE)?;
        // SAFETY: key opened above.
        let r = unsafe { RegDeleteValueW(key, VALUE) };
        // SAFETY: as above.
        unsafe {
            let _ = RegCloseKey(key);
        }
        if r != ERROR_SUCCESS && r != ERROR_FILE_NOT_FOUND {
            anyhow::bail!("RegDeleteValueW failed: {r:?}");
        }
        tracing::info!("autostart disabled");
    }
    Ok(())
}
