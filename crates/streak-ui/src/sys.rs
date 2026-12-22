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
    #[serde(skip)]
    pub rect: (i32, i32, i32, i32),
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
                    rect: {
                        let r = desc.DesktopCoordinates;
                        (r.left, r.top, r.right - r.left, r.bottom - r.top)
                    },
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

/// Whether a `streak.exe` process exists in this session.
pub fn recorder_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    use windows::core::HSTRING;
    let name = HSTRING::from(streak_core::ipc::RECORDER_MUTEX);
    // SAFETY: valid name; the handle is closed right away.
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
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

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Desktop screenshot of monitor `index` (DXGI order) scaled to ~320 px wide, as a BMP data URL.
/// GDI screen copy in the UI process only; never touches other processes.
pub fn monitor_thumbnail(index: u32) -> Result<String, String> {
    use windows::Win32::Graphics::Gdi::*;
    let m = monitors().into_iter().find(|m| m.index == index).ok_or("no such monitor")?;
    let (x, y, w, h) = m.rect;
    if w <= 0 || h <= 0 {
        return Err("empty monitor".into());
    }
    let tw: i32 = 320;
    let th: i32 = ((h as i64 * tw as i64 / w as i64) as i32).max(1);
    let stride = ((tw * 3 + 3) & !3) as usize;
    let mut px = vec![0u8; stride * th as usize];
    // SAFETY: standard GDI sequence; every handle is released/deleted below on all paths after creation.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("GetDC failed".into());
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, tw, th);
        let old = SelectObject(mem, bmp.into());
        let _ = SetStretchBltMode(mem, HALFTONE);
        let _ = SetBrushOrgEx(mem, 0, 0, None);
        let blt = StretchBlt(mem, 0, 0, tw, th, Some(screen), x, y, w, h, SRCCOPY);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw,
                biHeight: th, // bottom-up, matches BMP
                biPlanes: 1,
                biBitCount: 24,
                ..Default::default()
            },
            ..Default::default()
        };
        let lines = GetDIBits(mem, bmp, 0, th as u32, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !blt.as_bool() || lines == 0 {
            return Err("screen copy failed".into());
        }
    }
    let mut f = Vec::with_capacity(54 + px.len());
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&((54 + px.len()) as u32).to_le_bytes());
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&tw.to_le_bytes());
    f.extend_from_slice(&th.to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&24u16.to_le_bytes());
    f.extend_from_slice(&[0; 24]);
    f.extend_from_slice(&px);
    Ok(format!("data:image/bmp;base64,{}", b64(&f)))
}
