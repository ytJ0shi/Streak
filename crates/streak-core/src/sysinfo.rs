//! Small Windows system queries: free RAM and disk type.

use std::path::Path;

/// Currently available physical RAM in bytes (`GlobalMemoryStatusEx.ullAvailPhys`).
pub fn available_ram_bytes() -> Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut st = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `st` is a valid, correctly sized MEMORYSTATUSEX.
    unsafe { GlobalMemoryStatusEx(&mut st).ok()? };
    Some(st.ullAvailPhys)
}

/// Whether the volume holding `path` lives on a non-rotational disk.
///
/// `Some(true)` = SSD/NVMe, `Some(false)` = HDD (seek penalty), `None` = unknown
/// (network share, virtual disk, query unsupported). `path` need not exist; the nearest
/// existing ancestor is used.
pub fn is_ssd(path: &Path) -> Option<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    use windows::core::PCWSTR;

    let mut existing = path;
    while !existing.exists() {
        existing = existing.parent()?;
    }
    let canon = std::fs::canonicalize(existing).ok()?;
    let s = canon.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = s.as_bytes();
    if b.len() < 2 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
        return None; // UNC or unusual path
    }
    let vol: Vec<u16> = std::ffi::OsString::from(format!(r"\\.\{}:", b[0] as char))
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: plain Win32 calls with valid buffers; the handle is closed before returning.
    unsafe {
        let h = CreateFileW(
            PCWSTR(vol.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .ok()?;
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut out = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut ret = 0u32;
        let r = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const _),
            std::mem::size_of_val(&query) as u32,
            Some(&mut out as *mut _ as *mut _),
            std::mem::size_of_val(&out) as u32,
            Some(&mut ret),
            None,
        );
        let _ = CloseHandle(h);
        r.ok()?;
        Some(!out.IncursSeekPenalty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_ram_is_plausible() {
        assert!(available_ram_bytes().unwrap() > 64 << 20);
    }

    #[test]
    fn is_ssd_does_not_panic() {
        let _ = is_ssd(&std::env::temp_dir());
        let _ = is_ssd(Path::new(r"Z:\definitely\not\here"));
    }
}
