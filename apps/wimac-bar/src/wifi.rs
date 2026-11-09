//! Wi-Fi network list, connect and disconnect through the documented Native
//! Wi-Fi API (`wlanapi.dll`).
//!
//! Since Windows 11 24H2, listing nearby networks requires location access for
//! desktop apps; when denied, [`WifiList::LocationDenied`] is returned so the
//! panel can explain it and link to the privacy setting instead of showing an
//! empty list.

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE, LPARAM, WPARAM};
use windows::Win32::NetworkManagement::WiFi::{
    L2_NOTIFICATION_DATA, WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED,
    WLAN_AVAILABLE_NETWORK_HAS_PROFILE, WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_PARAMETERS,
    WLAN_INTERFACE_INFO_LIST, WLAN_NOTIFICATION_SOURCE_ACM, WlanCloseHandle, WlanConnect,
    WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList,
    WlanOpenHandle, WlanRegisterNotification, WlanScan, dot11_BSS_type_any,
    wlan_connection_mode_profile,
};
use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
use windows_core::{GUID, HSTRING, PCWSTR};

use crate::status::WM_APP_STATUS;

/// One network as shown in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    /// SSID (lossy UTF-8).
    pub ssid: String,
    /// Signal quality 0..=100.
    pub signal: u8,
    /// Requires a password/key.
    pub secured: bool,
    /// Currently connected.
    pub connected: bool,
    /// Saved profile name, if Windows has one (connectable without a prompt).
    pub profile: Option<String>,
}

/// Result of listing networks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiList {
    /// No Wi-Fi adapter or the service is unavailable.
    NoAdapter,
    /// Windows denied access (location permission).
    LocationDenied,
    /// Networks, connected first, then by signal strength.
    Networks(Vec<Network>),
}

/// Pure: merge duplicate SSIDs (one entry per profile/BSS type) keeping the
/// connected/profiled/strongest, drop hidden networks, and sort for display.
pub fn tidy(mut nets: Vec<Network>) -> Vec<Network> {
    nets.retain(|n| !n.ssid.is_empty());
    nets.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.profile.is_some().cmp(&a.profile.is_some()))
            .then(b.signal.cmp(&a.signal))
    });
    let mut out: Vec<Network> = Vec::new();
    for n in nets {
        if !out.iter().any(|o| o.ssid == n.ssid) {
            out.push(n);
        }
    }
    out
}

/// Pure: signal bars 1..=4 for a quality percentage.
pub fn bars(signal: u8) -> usize {
    match signal {
        0..=24 => 1,
        25..=49 => 2,
        50..=74 => 3,
        _ => 4,
    }
}

/// Open WLAN client session for the first Wi-Fi interface.
pub struct Wifi {
    handle: HANDLE,
    iface: Option<GUID>,
}

unsafe extern "system" fn on_wlan(
    data: *mut L2_NOTIFICATION_DATA,
    context: *mut core::ffi::c_void,
) {
    // Scan complete/failed and connection changes all warrant a redraw.
    let _ = data;
    let tid = context as usize as u32;
    // SAFETY: plain message to the UI thread; the context carries its id.
    let _ = unsafe { PostThreadMessageW(tid, WM_APP_STATUS, WPARAM(0), LPARAM(0)) };
}

impl Wifi {
    /// Open the client and register for scan/connection notifications that
    /// are posted to `ui_thread`.
    pub fn open(ui_thread: u32) -> Self {
        let mut version = 0u32;
        let mut handle = HANDLE::default();
        // SAFETY: valid out-pointers; client version 2 = Vista and later.
        if unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) } != 0 {
            return Self {
                handle: HANDLE::default(),
                iface: None,
            };
        }
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        // SAFETY: valid handle and out-pointer; the list is freed below.
        let iface = unsafe {
            if WlanEnumInterfaces(handle, None, &mut list) == 0 && !list.is_null() {
                let l = &*list;
                let first = (l.dwNumberOfItems > 0).then(|| l.InterfaceInfo[0].InterfaceGuid);
                WlanFreeMemory(list as *const _);
                first
            } else {
                None
            }
        };
        // SAFETY: the callback only posts a message; the thread id is passed by
        // value as the context pointer, so no memory is shared.
        unsafe {
            WlanRegisterNotification(
                handle,
                WLAN_NOTIFICATION_SOURCE_ACM,
                true,
                Some(on_wlan),
                Some(ui_thread as usize as *const _),
                None,
                None,
            );
        }
        Self { handle, iface }
    }

    /// Ask the adapter to rescan; results arrive via a notification.
    pub fn scan(&self) {
        if let Some(g) = &self.iface {
            // SAFETY: valid handle and interface GUID.
            unsafe { WlanScan(self.handle, g, None, None, None) };
        }
    }

    /// Current list of networks (from the adapter's cached scan results).
    pub fn list(&self) -> WifiList {
        let Some(g) = &self.iface else {
            return WifiList::NoAdapter;
        };
        let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
        // SAFETY: valid handle/GUID/out-pointer; freed with WlanFreeMemory.
        let rc = unsafe { WlanGetAvailableNetworkList(self.handle, g, 0, None, &mut list) };
        if rc == ERROR_ACCESS_DENIED.0 {
            return WifiList::LocationDenied;
        }
        if rc != 0 || list.is_null() {
            return WifiList::NoAdapter;
        }
        // SAFETY: on success `list` points to a header followed by
        // dwNumberOfItems entries (a C flexible array member).
        let nets = unsafe {
            let l = &*list;
            let items = std::slice::from_raw_parts(l.Network.as_ptr(), l.dwNumberOfItems as usize);
            let v: Vec<Network> = items.iter().map(to_network).collect();
            WlanFreeMemory(list as *const _);
            v
        };
        WifiList::Networks(tidy(nets))
    }

    /// Connect using a saved profile. Returns false if Windows refused.
    pub fn connect(&self, profile: &str) -> bool {
        let Some(g) = &self.iface else { return false };
        let name = HSTRING::from(profile);
        let params = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: PCWSTR(name.as_ptr()),
            dot11BssType: dot11_BSS_type_any,
            ..Default::default()
        };
        // SAFETY: parameters reference `name`, alive for the call.
        unsafe { WlanConnect(self.handle, g, &params, None) == 0 }
    }

    /// Disconnect the current network.
    pub fn disconnect(&self) {
        if let Some(g) = &self.iface {
            // SAFETY: valid handle and interface GUID.
            unsafe { WlanDisconnect(self.handle, g, None) };
        }
    }
}

impl Drop for Wifi {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: closes the handle opened in `open` (also unregisters callbacks).
            unsafe { WlanCloseHandle(self.handle, None) };
        }
    }
}

fn to_network(n: &WLAN_AVAILABLE_NETWORK) -> Network {
    let len = (n.dot11Ssid.uSSIDLength as usize).min(n.dot11Ssid.ucSSID.len());
    let ssid = String::from_utf8_lossy(&n.dot11Ssid.ucSSID[..len]).into_owned();
    let profile_len = n
        .strProfileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(n.strProfileName.len());
    let has_profile = n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0;
    Network {
        ssid,
        signal: n.wlanSignalQuality.min(100) as u8,
        secured: n.bSecurityEnabled.as_bool(),
        connected: n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
        profile: (has_profile && profile_len > 0)
            .then(|| String::from_utf16_lossy(&n.strProfileName[..profile_len])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(ssid: &str, signal: u8, connected: bool, profile: bool) -> Network {
        Network {
            ssid: ssid.into(),
            signal,
            secured: true,
            connected,
            profile: profile.then(|| ssid.to_string()),
        }
    }

    #[test]
    fn tidy_dedupes_hides_and_orders() {
        let out = tidy(vec![
            net("Cafe", 90, false, false),
            net("Home", 40, false, true),
            net("Home", 40, true, true),
            net("", 99, false, false),
            net("Cafe", 30, false, false),
            net("Office", 70, false, false),
        ]);
        let names: Vec<_> = out.iter().map(|n| (n.ssid.as_str(), n.connected)).collect();
        assert_eq!(names, [("Home", true), ("Cafe", false), ("Office", false)]);
        assert_eq!(out[1].signal, 90, "kept the strongest duplicate");
    }

    #[test]
    fn bars_cover_the_range() {
        assert_eq!(bars(0), 1);
        assert_eq!(bars(49), 2);
        assert_eq!(bars(74), 3);
        assert_eq!(bars(100), 4);
    }
}

#[cfg(test)]
mod live {
    /// Prints what this machine reports; never fails on hardware differences.
    #[test]
    fn live_list_smoke() {
        let w = super::Wifi::open(0);
        match w.list() {
            super::WifiList::Networks(n) => eprintln!("LIVE networks={}", n.len()),
            other => eprintln!("LIVE {other:?}"),
        }
    }
}
