//! Audio devices, microphone and per-application volume through documented
//! Core Audio APIs (`IMMDeviceEnumerator`, `IAudioEndpointVolume`,
//! `IAudioSessionManager2`, `ISimpleAudioVolume`).
//!
//! Changing the *default* device has no public Windows API (see ADR-010), so
//! this module only reads device names; switching opens Windows Sound settings.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, EDataFlow, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
    eCapture, eConsole, eRender,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_core::{Interface, PWSTR, Result};

/// One application in the mixer (all of its sessions on the default output).
#[derive(Clone)]
pub struct AppVolume {
    /// Display name, e.g. "Spotify" or "System sounds".
    pub name: String,
    /// Volume of the first session (sessions of one app are kept in sync).
    pub volume: f32,
    /// Mute state of the first session.
    pub muted: bool,
    /// Executable path, for the icon (`None` for System sounds).
    pub path: Option<String>,
    controls: Vec<ISimpleAudioVolume>,
}

impl AppVolume {
    /// Set the volume of every session of this app.
    pub fn set_volume(&self, v: f32) {
        for c in &self.controls {
            // SAFETY: valid session control; value clamped to 0..=1.
            unsafe {
                let _ = c.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null());
                if v > 0.0 {
                    let _ = c.SetMute(false, std::ptr::null());
                }
            }
        }
    }

    /// Toggle mute for every session of this app.
    pub fn toggle_mute(&self) {
        for c in &self.controls {
            // SAFETY: valid session control.
            let _ = unsafe { c.SetMute(!self.muted, std::ptr::null()) };
        }
    }

    /// Re-read volume and mute from the first session.
    pub fn reload(&mut self) {
        if let Some(c) = self.controls.first() {
            // SAFETY: valid session control.
            unsafe {
                self.volume = c.GetMasterVolume().unwrap_or(self.volume);
                self.muted = c.GetMute().map(|m| m.as_bool()).unwrap_or(self.muted);
            }
        }
    }
}

/// Pure: friendly app name from an executable path ("C:\\…\\spotify.exe" → "Spotify").
pub fn app_name_from_path(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file);
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Pure: merge entries with the same name (an app can own several sessions),
/// keep System sounds last, others alphabetical.
pub fn group(mut apps: Vec<AppVolume>) -> Vec<AppVolume> {
    let mut out: Vec<AppVolume> = Vec::new();
    for a in apps.drain(..) {
        if let Some(existing) = out.iter_mut().find(|o| o.name == a.name) {
            existing.controls.extend(a.controls);
        } else {
            out.push(a);
        }
    }
    out.sort_by(|a, b| {
        let sys = |x: &AppVolume| x.name == SYSTEM_SOUNDS;
        sys(a)
            .cmp(&sys(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

const SYSTEM_SOUNDS: &str = "System sounds";

/// An active audio device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    /// Endpoint id (for switching).
    pub id: String,
    /// Friendly name.
    pub name: String,
    /// Currently the default device.
    pub is_default: bool,
}

/// Core Audio access for the volume panel. Create on the UI (STA) thread.
pub struct Audio {
    enumerator: IMMDeviceEnumerator,
}

impl Audio {
    /// Create the device enumerator.
    pub fn new() -> Result<Self> {
        // SAFETY: COM is initialised on this thread by the caller.
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        Ok(Self { enumerator })
    }

    fn default_device(&self, flow: EDataFlow) -> Option<IMMDevice> {
        // SAFETY: valid enumerator.
        unsafe { self.enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok() }
    }

    /// Friendly name of the default output (`true`) or input (`false`) device.
    pub fn device_name(&self, output: bool) -> Option<String> {
        friendly_name(&self.default_device(if output { eRender } else { eCapture })?)
    }

    /// Active output (`true`) or input devices, default first, then by name.
    pub fn devices(&self, output: bool) -> Vec<AudioDevice> {
        let flow = if output { eRender } else { eCapture };
        let default_id = self.default_device(flow).and_then(|d| device_id(&d));
        let mut out = Vec::new();
        // SAFETY: valid enumerator; each device is used only while alive.
        unsafe {
            let Ok(list) = self
                .enumerator
                .EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
            else {
                return out;
            };
            for i in 0..list.GetCount().unwrap_or(0) {
                let Ok(dev) = list.Item(i) else { continue };
                let Some(id) = device_id(&dev) else { continue };
                let name = friendly_name(&dev).unwrap_or_else(|| "Audio device".into());
                out.push(AudioDevice {
                    is_default: Some(&id) == default_id.as_ref(),
                    id,
                    name,
                });
            }
        }
        out.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        out
    }

    /// Volume control of the default microphone, if any.
    pub fn microphone(&self) -> Option<IAudioEndpointVolume> {
        let dev = self.default_device(eCapture)?;
        // SAFETY: valid device.
        unsafe { dev.Activate(CLSCTX_ALL, None).ok() }
    }

    /// Applications with an audio session on the default output.
    pub fn apps(&self) -> Vec<AppVolume> {
        let Some(dev) = self.default_device(eRender) else {
            return Vec::new();
        };
        let mut apps = Vec::new();
        // SAFETY: valid device; each COM pointer is used only while alive.
        unsafe {
            let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                return apps;
            };
            let Ok(list) = mgr.GetSessionEnumerator() else {
                return apps;
            };
            for i in 0..list.GetCount().unwrap_or(0) {
                let Ok(ctl) = list.GetSession(i) else {
                    continue;
                };
                if ctl.GetState().ok() == Some(AudioSessionStateExpired) {
                    continue;
                }
                let (Ok(ctl2), Ok(vol)) = (
                    ctl.cast::<IAudioSessionControl2>(),
                    ctl.cast::<ISimpleAudioVolume>(),
                ) else {
                    continue;
                };
                let path = if ctl2.IsSystemSoundsSession() == S_OK {
                    None
                } else {
                    match ctl2.GetProcessId().ok().and_then(process_path) {
                        Some(p) => Some(p),
                        None => continue,
                    }
                };
                let name = match &path {
                    None => SYSTEM_SOUNDS.to_string(),
                    Some(p) => file_description(p).unwrap_or_else(|| app_name_from_path(p)),
                };
                apps.push(AppVolume {
                    name,
                    volume: vol.GetMasterVolume().unwrap_or(1.0),
                    muted: vol.GetMute().map(|m| m.as_bool()).unwrap_or(false),
                    path,
                    controls: vec![vol],
                });
            }
        }
        group(apps)
    }
}

/// Endpoint id string of a device.
fn device_id(dev: &IMMDevice) -> Option<String> {
    // SAFETY: the returned PWSTR is freed with CoTaskMemFree exactly once.
    unsafe {
        let p = dev.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Friendly name of a device ("Speakers (AB13X USB Audio)").
fn friendly_name(dev: &IMMDevice) -> Option<String> {
    // SAFETY: read-only property store; the PWSTR from PropVariantToStringAlloc
    // is freed with CoTaskMemFree exactly once.
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let p: PWSTR = PropVariantToStringAlloc(&value).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// The executable's `FileDescription` (e.g. "Microsoft Edge"), as Windows
/// shows in its own volume mixer. `None` if the file has no version resource.
pub fn file_description(path: &str) -> Option<String> {
    let wide = windows_core::HSTRING::from(path);
    // SAFETY: `data` is sized by GetFileVersionInfoSizeW; VerQueryValueW returns
    // pointers into `data`, which outlives every use below; lengths are checked.
    unsafe {
        let size = GetFileVersionInfoSizeW(&wide, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&wide, None, size, data.as_mut_ptr().cast()).ok()?;
        // First language/code page pair from the translation table.
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let ok = VerQueryValueW(
            data.as_ptr().cast(),
            windows_core::w!(r"\VarFileInfo\Translation"),
            &mut ptr,
            &mut len,
        );
        if !ok.as_bool() || len < 4 || ptr.is_null() {
            return None;
        }
        let pair = *(ptr as *const [u16; 2]);
        let key = windows_core::HSTRING::from(format!(
            r"\StringFileInfo\{:04x}{:04x}\FileDescription",
            pair[0], pair[1]
        ));
        let ok = VerQueryValueW(data.as_ptr().cast(), &key, &mut ptr, &mut len);
        if !ok.as_bool() || len == 0 || ptr.is_null() {
            return None;
        }
        // `len` counts UTF-16 units including the terminator.
        let units = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        let s = String::from_utf16_lossy(&units[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Full image path of a process (no injection; query-only access).
pub fn process_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: query-limited handle closed below; buffer and size are valid.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_paths() {
        assert_eq!(
            app_name_from_path(r"C:\Program Files\Spotify\spotify.exe"),
            "Spotify"
        );
        assert_eq!(app_name_from_path("chrome.EXE"), "Chrome");
        assert_eq!(app_name_from_path(""), "");
    }

    fn app(name: &str) -> AppVolume {
        AppVolume {
            name: name.into(),
            volume: 1.0,
            muted: false,
            path: None,
            controls: Vec::new(),
        }
    }

    #[test]
    fn group_merges_and_orders_system_last() {
        let out = group(vec![
            app(SYSTEM_SOUNDS),
            app("zoom"),
            app("Chrome"),
            app("Chrome"),
        ]);
        let names: Vec<_> = out.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Chrome", "zoom", SYSTEM_SOUNDS]);
    }
}
