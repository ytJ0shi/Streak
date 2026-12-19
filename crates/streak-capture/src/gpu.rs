//! The one D3D11 device shared by capture, conversion and encoder.
use crate::monitors::MonitorInfo;
use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// GPU vendor from the DXGI adapter `VendorId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Other(u32),
}

impl GpuVendor {
    pub fn from_vendor_id(id: u32) -> Self {
        match id {
            0x1002 | 0x1022 => Self::Amd,
            0x10DE => Self::Nvidia,
            0x8086 => Self::Intel,
            o => Self::Other(o),
        }
    }

    /// Vendor of DXGI adapter `index` (None if it can't be queried).
    pub fn of_adapter(index: u32) -> Option<Self> {
        // SAFETY: plain DXGI enumeration.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let adapter = factory.EnumAdapters1(index).ok()?;
            Some(Self::from_vendor_id(adapter.GetDesc1().ok()?.VendorId))
        }
    }
}

/// D3D11 device + immediate context, created with BGRA and VIDEO support on the adapter that drives
/// a given monitor. Multithread protection is enabled because capture, conversion and the encoder's
/// D3D11VA layer use it from different threads.
pub struct GpuContext {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub adapter_name: String,
    pub vendor: GpuVendor,
}

impl GpuContext {
    /// Create the device on the adapter of `monitor`.
    pub fn for_monitor(monitor: &MonitorInfo) -> Result<Self> {
        // SAFETY: standard D3D11 device creation; out-parameters are valid for the duration of the calls.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let adapter = factory
                .EnumAdapters1(monitor.adapter_index)
                .with_context(|| format!("adapter {} not found", monitor.adapter_index))?;
            let desc = adapter.GetDesc1()?;
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let adapter_name = String::from_utf16_lossy(&desc.Description[..end]);
            let vendor = GpuVendor::from_vendor_id(desc.VendorId);
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice")?;
            let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned no device"))?;
            let context =
                context.ok_or_else(|| anyhow!("D3D11CreateDevice returned no context"))?;
            let mt: ID3D11Multithread = device.cast()?;
            let _ = mt.SetMultithreadProtected(true);
            tracing::info!(
                "D3D11 device on {adapter_name} ({vendor:?}) for monitor {}",
                monitor.name
            );
            Ok(Self {
                device,
                context,
                adapter_name,
                vendor,
            })
        }
    }
}
