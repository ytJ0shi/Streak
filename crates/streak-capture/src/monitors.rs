//! Monitor enumeration through DXGI (adapter order, then output order).
use anyhow::{Context, Result, anyhow};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR, MONITORINFO,
};
use windows::core::PCWSTR;

/// One desktop monitor. Virtual displays (e.g. Parsec) are listed like any other.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    /// Stable-per-session index used by [`crate::CaptureConfig::monitor`].
    pub index: usize,
    /// GDI device name, e.g. `\\.\DISPLAY1`.
    pub name: String,
    /// Description of the adapter the monitor is attached to.
    pub adapter_name: String,
    /// Index of that adapter in DXGI enumeration order.
    pub adapter_index: u32,
    /// Top-left corner on the virtual desktop in physical pixels.
    pub x: i32,
    pub y: i32,
    /// Current resolution in physical pixels.
    pub width: u32,
    pub height: u32,
    /// Current refresh rate in Hz (0 when unknown).
    pub refresh_hz: u32,
    pub primary: bool,
    pub(crate) hmonitor: isize,
}

impl MonitorInfo {
    pub(crate) fn hmonitor(&self) -> HMONITOR {
        HMONITOR(self.hmonitor as *mut _)
    }
}

fn wide_to_string(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// List all monitors attached to the desktop.
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    let mut list = Vec::new();
    // SAFETY: DXGI/GDI calls with valid out-parameters; all COM objects are released on drop.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let adapter_name = adapter
                .GetDesc1()
                .map(|d| wide_to_string(&d.Description))
                .unwrap_or_default();
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let desc = match output.GetDesc() {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!("IDXGIOutput::GetDesc failed: {e}");
                        continue;
                    }
                };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let name = wide_to_string(&desc.DeviceName);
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
                list.push(MonitorInfo {
                    index: list.len(),
                    name,
                    adapter_name: adapter_name.clone(),
                    adapter_index: a,
                    x: desc.DesktopCoordinates.left,
                    y: desc.DesktopCoordinates.top,
                    width,
                    height,
                    refresh_hz,
                    primary,
                    hmonitor: desc.Monitor.0 as isize,
                });
            }
            a += 1;
        }
    }
    if list.is_empty() {
        return Err(anyhow!("no monitors found"));
    }
    Ok(list)
}
