//! Audio endpoints for the mic dropdown. Names are the friendly names the recorder looks up.

use serde::Serialize;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
    eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STGM_READ,
};

#[derive(Serialize)]
pub struct AudioDevice {
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDevices {
    inputs: Vec<AudioDevice>,
    outputs: Vec<AudioDevice>,
    default_input: Option<String>,
}

fn name_of(dev: &IMMDevice) -> Option<String> {
    // SAFETY: read-only property access on a live device; the PROPVARIANT frees itself on drop.
    let name = unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        store.GetValue(&PKEY_Device_FriendlyName).ok()?.to_string()
    };
    (!name.is_empty()).then_some(name)
}

/// Active endpoints of one direction. Equal names are listed once: the config stores only the name.
fn endpoints(en: &IMMDeviceEnumerator, flow: EDataFlow) -> windows::core::Result<Vec<AudioDevice>> {
    let mut out: Vec<AudioDevice> = Vec::new();
    // SAFETY: enumeration on a live enumerator.
    unsafe {
        let all = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let Some(name) = all.Item(i).ok().and_then(|d| name_of(&d)) else {
                continue;
            };
            if !out.iter().any(|d| d.name == name) {
                out.push(AudioDevice { name });
            }
        }
    }
    Ok(out)
}

fn query() -> windows::core::Result<AudioDevices> {
    // SAFETY: COM init on a worker thread (an existing apartment is fine) and standard instantiation.
    let en: IMMDeviceEnumerator = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?
    };
    // SAFETY: a missing default endpoint is reported as an error.
    let default_input = unsafe { en.GetDefaultAudioEndpoint(eCapture, eConsole) };
    Ok(AudioDevices {
        inputs: endpoints(&en, eCapture)?,
        outputs: endpoints(&en, eRender)?,
        default_input: default_input.ok().and_then(|d| name_of(&d)),
    })
}

#[tauri::command]
pub async fn list_audio_devices() -> Result<AudioDevices, String> {
    tauri::async_runtime::spawn_blocking(|| query().map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_without_error() {
        let d = query().unwrap();
        assert!(
            d.inputs
                .iter()
                .chain(&d.outputs)
                .all(|d| !d.name.is_empty())
        );
    }
}
