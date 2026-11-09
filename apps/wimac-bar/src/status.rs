//! Status items (volume, network, battery): state, glyph mapping, and
//! event-driven sources. Every source posts [`WM_APP_STATUS`] to the UI thread
//! when something changes; nothing is polled.
//!
//! These are WiMac's own indicators. Third-party tray icons stay in the Windows
//! taskbar: hosting them would mean replacing the shell tray (ADR-008).

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HANDLE, LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GetBestInterfaceEx, GetIfEntry2, GetNetworkConnectivityHint,
    IF_TYPE_IEEE80211, MIB_IF_ROW2, NotifyNetworkConnectivityHintChange,
};

use windows::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, NL_NETWORK_CONNECTIVITY_HINT,
    NetworkConnectivityLevelHintConstrainedInternetAccess,
    NetworkConnectivityLevelHintInternetAccess, SOCKADDR, SOCKADDR_IN,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
use windows_core::{Result, implement};

/// Thread message: a status source changed; re-read and redraw.
pub const WM_APP_STATUS: u32 = WM_APP + 4;

/// Network state as shown in the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// No connectivity, or connected without internet.
    Offline,
    /// Internet via Wi-Fi.
    Wifi,
    /// Internet via a wired or other adapter.
    Wired,
}

/// A snapshot of all status items.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    /// Master volume 0..=1 and mute, if an output device exists.
    pub volume: Option<(f32, bool)>,
    /// Network connectivity.
    pub network: Network,
    /// Battery percent and charging flag, if the device has a battery.
    pub battery: Option<(u8, bool)>,
}

/// Segoe Fluent Icons code points (shipped with Windows 11).
pub mod glyph {
    /// Muted speaker.
    pub const MUTE: char = '\u{E74F}';
    /// Speaker with 0..=3 waves.
    pub const VOLUME: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
    /// Wi-Fi.
    pub const WIFI: char = '\u{E701}';
    /// Ethernet.
    pub const WIRED: char = '\u{E839}';
    /// No network.
    pub const OFFLINE: char = '\u{F384}';
    /// Battery 0..=9 tenths, then full.
    pub const BATTERY: [char; 11] = [
        '\u{E850}', '\u{E851}', '\u{E852}', '\u{E853}', '\u{E854}', '\u{E855}', '\u{E856}',
        '\u{E857}', '\u{E858}', '\u{E859}', '\u{E83F}',
    ];
    /// Charging battery 0..=9 tenths, then full.
    pub const CHARGING: [char; 11] = [
        '\u{E85A}', '\u{E85B}', '\u{E85C}', '\u{E85D}', '\u{E85E}', '\u{E85F}', '\u{E860}',
        '\u{E861}', '\u{E862}', '\u{E83E}', '\u{EA93}',
    ];
}

/// Glyph for a volume level.
pub fn volume_glyph(level: f32, muted: bool) -> char {
    if muted || level <= 0.0 {
        return glyph::MUTE;
    }
    let i = if level < 0.34 {
        1
    } else if level < 0.67 {
        2
    } else {
        3
    };
    glyph::VOLUME[i]
}

/// Glyph for the network state.
pub fn network_glyph(n: Network) -> char {
    match n {
        Network::Offline => glyph::OFFLINE,
        Network::Wifi => glyph::WIFI,
        Network::Wired => glyph::WIRED,
    }
}

/// Glyph for a battery percentage.
pub fn battery_glyph(percent: u8, charging: bool) -> char {
    let i = usize::from(percent.min(100) / 10);
    if charging {
        glyph::CHARGING[i]
    } else {
        glyph::BATTERY[i]
    }
}

/// Accessible description, e.g. "Volume 40%, Wi-Fi, Battery 80% charging".
pub fn describe(s: &Status) -> String {
    let mut parts = Vec::new();
    match s.volume {
        Some((_, true)) => parts.push("Volume muted".to_string()),
        Some((v, false)) => parts.push(format!("Volume {}%", (v * 100.0).round() as u32)),
        None => {}
    }
    parts.push(
        match s.network {
            Network::Offline => "No internet",
            Network::Wifi => "Wi-Fi",
            Network::Wired => "Ethernet",
        }
        .to_string(),
    );
    if let Some((p, c)) = s.battery {
        parts.push(format!("Battery {p}%{}", if c { " charging" } else { "" }));
    }
    parts.join(", ")
}

/// UI thread id for callbacks that Windows runs on its own threads without a
/// usable context (the network hint callback). Set once at startup.
static UI_THREAD: AtomicU32 = AtomicU32::new(0);

fn notify_ui() {
    let tid = UI_THREAD.load(Ordering::Acquire);
    if tid != 0 {
        // SAFETY: posting a plain message to the UI thread; no pointers.
        let _ = unsafe { PostThreadMessageW(tid, WM_APP_STATUS, WPARAM(0), LPARAM(0)) };
    }
}

/// Core Audio volume-change callback; runs on an audio thread.
#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback;

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, _data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        notify_ui();
        Ok(())
    }
}

/// Live status sources. Dropping this unregisters every callback.
pub struct StatusSources {
    endpoint: Option<IAudioEndpointVolume>,
    volume_cb: Option<IAudioEndpointVolumeCallback>,
    net_handle: HANDLE,
}

impl StatusSources {
    /// Register for change notifications. Call on the UI thread after COM init.
    /// Each source is optional: failure leaves that item hidden or static.
    pub fn start(ui_thread: u32) -> Self {
        UI_THREAD.store(ui_thread, Ordering::Release);
        let (endpoint, volume_cb) = match open_endpoint() {
            Ok(ep) => {
                let cb: IAudioEndpointVolumeCallback = VolumeCallback.into();
                // SAFETY: valid endpoint and callback; unregistered in Drop.
                match unsafe { ep.RegisterControlChangeNotify(&cb) } {
                    Ok(()) => (Some(ep), Some(cb)),
                    Err(_) => (Some(ep), None),
                }
            }
            Err(_) => (None, None),
        };
        let mut net_handle = HANDLE::default();
        // SAFETY: static callback with no context; handle cancelled in Drop.
        let _ = unsafe {
            NotifyNetworkConnectivityHintChange(Some(on_network_hint), None, false, &mut net_handle)
        };
        Self {
            endpoint,
            volume_cb,
            net_handle,
        }
    }

    /// The default output endpoint, for the volume panel.
    pub fn endpoint(&self) -> Option<IAudioEndpointVolume> {
        self.endpoint.clone()
    }

    /// Read every item now.
    pub fn read(&self) -> Status {
        Status {
            volume: self.endpoint.as_ref().and_then(read_volume),
            network: read_network(),
            battery: read_battery(),
        }
    }
}

impl Drop for StatusSources {
    fn drop(&mut self) {
        // SAFETY: undoing exactly the registrations made in `start`.
        unsafe {
            if let (Some(ep), Some(cb)) = (&self.endpoint, &self.volume_cb) {
                let _ = ep.UnregisterControlChangeNotify(cb);
            }
            if !self.net_handle.is_invalid() {
                let _ = CancelMibChangeNotify2(self.net_handle);
            }
        }
    }
}

unsafe extern "system" fn on_network_hint(
    _context: *const core::ffi::c_void,
    _hint: NL_NETWORK_CONNECTIVITY_HINT,
) {
    notify_ui();
}

fn open_endpoint() -> Result<IAudioEndpointVolume> {
    // SAFETY: COM is initialised on this thread by the caller.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        device.Activate(CLSCTX_ALL, None)
    }
}

fn read_volume(ep: &IAudioEndpointVolume) -> Option<(f32, bool)> {
    // SAFETY: valid endpoint interface.
    unsafe {
        let level = ep.GetMasterVolumeLevelScalar().ok()?;
        let muted = ep.GetMute().ok()?.as_bool();
        Some((level, muted))
    }
}

fn read_network() -> Network {
    let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
    // SAFETY: valid out-pointer.
    if unsafe { GetNetworkConnectivityHint(&mut hint) }.is_err() {
        return Network::Offline;
    }
    let level = hint.ConnectivityLevel;
    if level != NetworkConnectivityLevelHintInternetAccess
        && level != NetworkConnectivityLevelHintConstrainedInternetAccess
    {
        return Network::Offline;
    }
    if is_wifi_route() {
        Network::Wifi
    } else {
        Network::Wired
    }
}

/// Is the interface Windows would use for a public IPv4 route a Wi-Fi adapter?
/// No packets are sent: this only consults the local routing table.
fn is_wifi_route() -> bool {
    let dest = SOCKADDR_IN {
        sin_family: AF_INET,
        // 1.1.1.1: any public address works; only the route lookup matters.
        sin_addr: IN_ADDR {
            S_un: windows::Win32::Networking::WinSock::IN_ADDR_0 {
                S_addr: u32::from_ne_bytes([1, 1, 1, 1]),
            },
        },
        ..Default::default()
    };
    let mut index = 0u32;
    // SAFETY: `dest` is a valid SOCKADDR_IN viewed as SOCKADDR; out-pointer valid.
    let ok =
        unsafe { GetBestInterfaceEx(&dest as *const SOCKADDR_IN as *const SOCKADDR, &mut index) };
    if ok != 0 {
        return false;
    }
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: row initialised with the index to query.
    unsafe { GetIfEntry2(&mut row) }.is_ok() && row.Type == IF_TYPE_IEEE80211
}

/// Battery percent and charging flag, or `None` without a system battery.
pub fn read_battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: valid out-pointer.
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    // BatteryFlag 128 = no system battery; 255 = unknown; percent 255 = unknown.
    if s.BatteryFlag & 128 != 0 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    let charging = s.BatteryFlag & 8 != 0 || s.ACLineStatus == 1;
    Some((s.BatteryLifePercent, charging))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_glyph_steps() {
        assert_eq!(volume_glyph(0.5, true), glyph::MUTE);
        assert_eq!(volume_glyph(0.0, false), glyph::MUTE);
        assert_eq!(volume_glyph(0.2, false), glyph::VOLUME[1]);
        assert_eq!(volume_glyph(0.5, false), glyph::VOLUME[2]);
        assert_eq!(volume_glyph(1.0, false), glyph::VOLUME[3]);
    }

    #[test]
    fn battery_glyph_buckets_and_clamps() {
        assert_eq!(battery_glyph(0, false), glyph::BATTERY[0]);
        assert_eq!(battery_glyph(59, false), glyph::BATTERY[5]);
        assert_eq!(battery_glyph(100, false), glyph::BATTERY[10]);
        assert_eq!(battery_glyph(250, true), glyph::CHARGING[10]);
    }

    #[test]
    fn description_reads_naturally() {
        let s = Status {
            volume: Some((0.4, false)),
            network: Network::Wifi,
            battery: Some((80, true)),
        };
        assert_eq!(describe(&s), "Volume 40%, Wi-Fi, Battery 80% charging");
        let s = Status {
            volume: None,
            network: Network::Offline,
            battery: None,
        };
        assert_eq!(describe(&s), "No internet");
    }

    #[test]
    fn reads_live_status_without_panicking() {
        // Smoke test against the real machine; values vary by hardware.
        let _ = read_network();
        let _ = read_battery();
    }
}
