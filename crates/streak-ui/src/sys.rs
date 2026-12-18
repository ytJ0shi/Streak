//! Windows queries: monitor list (DXGI order, same as the recorder), running executables, launching streak.exe.

use serde::Serialize;
use std::os::windows::process::CommandExt;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITORINFO,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::core::PCWSTR;

#[derive(Serialize)]
pub struct Monitor {
    /// Index used by `Config::monitor`.
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub primary: bool,
}

fn wide(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

pub fn monitors() -> Vec<Monitor> {
    let mut list = Vec::new();
    // SAFETY: DXGI/GDI calls with valid out-parameters; COM objects release on drop.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return list;
        };
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let mut mode = DEVMODEW {
                    dmSize: size_of::<DEVMODEW>() as u16,
                    ..Default::default()
                };
                let (width, height, refresh_hz) = if EnumDisplaySettingsW(
                    PCWSTR(desc.DeviceName.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut mode,
                )
                .as_bool()
                {
                    (mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency)
                } else {
                    let r = desc.DesktopCoordinates;
                    (
                        (r.right - r.left).max(0) as u32,
                        (r.bottom - r.top).max(0) as u32,
                        0,
                    )
                };
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let primary =
                    GetMonitorInfoW(desc.Monitor, &mut mi).as_bool() && (mi.dwFlags & 1) != 0;
                list.push(Monitor {
                    index: list.len() as u32,
                    name: wide(&desc.DeviceName),
                    width,
                    height,
                    refresh_hz,
                    primary,
                });
            }
        }
    }
    list
}

/// Unique executable names of running processes, sorted case-insensitively.
pub fn running_apps() -> Vec<String> {
    let mut names = Vec::new();
    // SAFETY: snapshot handle is closed by `windows` on drop; entry struct is initialised with dwSize.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return names;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                names.push(wide(&e.szExeFile));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
    }
    names.retain(|n| n.to_ascii_lowercase().ends_with(".exe"));
    names.sort_by_key(|n| n.to_ascii_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// Starts `streak.exe` from this exe's directory, detached.
pub fn start_recorder() -> Result<(), String> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("no exe directory")?
        .to_path_buf();
    let exe = dir.join("streak.exe");
    if !exe.exists() {
        return Err(format!("{} not found", exe.display()));
    }
    std::process::Command::new(&exe)
        .current_dir(&dir)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Free bytes on the volume holding `path` (0 on failure; walks up to an existing ancestor).
pub fn free_space(path: &std::path::Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut p = path;
    while !p.exists() {
        match p.parent() {
            Some(x) => p = x,
            None => return 0,
        }
    }
    let w: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: `w` is NUL-terminated and `free` is a valid out-pointer.
    let ok = unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) };
    if ok.is_ok() { free } else { 0 }
}
