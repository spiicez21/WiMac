//! Wi-Fi and Bluetooth radio state and toggles via the documented WinRT
//! `Windows.Devices.Radios` API, plus the connected network's profile name.
//!
//! WinRT async calls are joined on a dedicated MTA worker thread so the UI
//! thread never blocks. The worker posts [`WM_APP_STATUS`] only when the
//! snapshot actually changes, so a refresh request can never feed back into
//! another refresh.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Foundation::TypedEventHandler;
use windows::Networking::Connectivity::NetworkInformation;
use windows::Networking::NetworkOperators::{
    NetworkOperatorTetheringManager, TetheringCapability, TetheringOperationalState,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
use windows_core::IInspectable;

use crate::bluetooth::{BtDevice, Watch};
use crate::status::WM_APP_STATUS;

/// What the Control Center shows. `None` = the device has no such radio.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RadioSnapshot {
    /// Wi-Fi radio on/off.
    pub wifi: Option<bool>,
    /// Bluetooth radio on/off.
    pub bluetooth: Option<bool>,
    /// Name of the network providing internet access, if any.
    pub network_name: Option<String>,
    /// Mobile hotspot on/off; `None` when there is no connection to share.
    pub hotspot: Option<bool>,
    /// Paired Bluetooth devices (empty while Bluetooth is off).
    pub bluetooth_devices: Vec<BtDevice>,
}

/// Which radio to toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// Wi-Fi.
    Wifi,
    /// Bluetooth.
    Bluetooth,
    /// Mobile hotspot (tethering).
    Hotspot,
}

enum Command {
    Refresh,
    Toggle(Which),
    Stop,
}

/// Handle to the radio worker. Dropping it stops the thread.
pub struct Radios {
    tx: Sender<Command>,
    state: Arc<Mutex<RadioSnapshot>>,
    worker: Option<JoinHandle<()>>,
}

impl Radios {
    /// Start the worker; it posts to `ui_thread` when the snapshot changes.
    pub fn start(ui_thread: u32) -> Self {
        let (tx, rx) = channel();
        let state = Arc::new(Mutex::new(RadioSnapshot::default()));
        let shared = state.clone();
        let refresh_tx = tx.clone();
        let worker = std::thread::Builder::new()
            .name("wimac-radios".into())
            .spawn(move || worker(rx, refresh_tx, shared, ui_thread))
            .ok();
        let _ = tx.send(Command::Refresh);
        Self { tx, state, worker }
    }

    /// Latest snapshot (never blocks on WinRT).
    pub fn snapshot(&self) -> RadioSnapshot {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Ask the worker to re-read state (e.g. after a network change).
    pub fn refresh(&self) {
        let _ = self.tx.send(Command::Refresh);
    }

    /// Flip a radio on or off.
    pub fn toggle(&self, which: Which) {
        let _ = self.tx.send(Command::Toggle(which));
    }
}

impl Drop for Radios {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn post(ui_thread: u32) {
    // SAFETY: posting a plain message to the UI thread; no pointers.
    let _ = unsafe { PostThreadMessageW(ui_thread, WM_APP_STATUS, WPARAM(0), LPARAM(0)) };
}

fn find(radios: &[Radio], kind: RadioKind) -> Option<&Radio> {
    radios.iter().find(|r| r.Kind().ok() == Some(kind))
}

/// Tethering manager for the current internet connection, if sharing is allowed.
fn tethering() -> Option<NetworkOperatorTetheringManager> {
    let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
    let cap =
        NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&profile)
            .ok()?;
    if cap != TetheringCapability::Enabled {
        return None;
    }
    NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile).ok()
}

fn hotspot_state() -> Option<bool> {
    let state = tethering()?.TetheringOperationalState().ok()?;
    Some(state == TetheringOperationalState::On)
}

fn toggle_hotspot() {
    let Some(m) = tethering() else { return };
    let on = m.TetheringOperationalState().ok() == Some(TetheringOperationalState::On);
    let result = if on {
        m.StopTetheringAsync()
    } else {
        m.StartTetheringAsync()
    }
    .and_then(|op| op.join());
    if let Err(e) = result {
        eprintln!("wimac-bar: hotspot toggle failed: {e}");
    }
}

fn read(radios: &[Radio], bt: Vec<BtDevice>) -> RadioSnapshot {
    let on = |k| {
        find(radios, k)
            .and_then(|r| r.State().ok())
            .map(|s| s == RadioState::On)
    };
    let network_name = NetworkInformation::GetInternetConnectionProfile()
        .and_then(|p| p.ProfileName())
        .ok()
        .map(|n| n.to_string())
        .filter(|n| !n.is_empty());
    RadioSnapshot {
        wifi: on(RadioKind::WiFi),
        bluetooth: on(RadioKind::Bluetooth),
        network_name,
        hotspot: hotspot_state(),
        bluetooth_devices: bt,
    }
}

fn worker(
    rx: Receiver<Command>,
    tx: Sender<Command>,
    state: Arc<Mutex<RadioSnapshot>>,
    ui_thread: u32,
) {
    // SAFETY: this thread's own COM apartment, balanced by CoUninitialize below.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    let radios: Vec<Radio> = Radio::GetRadiosAsync()
        .and_then(|op| op.join())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default();
    // Re-read when any radio changes state (e.g. airplane mode, hardware key).
    let tokens: Vec<(Radio, i64)> = radios
        .iter()
        .filter_map(|r| {
            let tx = tx.clone();
            let handler = TypedEventHandler::<Radio, IInspectable>::new(move |_, _| {
                let _ = tx.send(Command::Refresh);
                Ok(())
            });
            r.StateChanged(&handler).ok().map(|t| (r.clone(), t))
        })
        .collect();

    // Paired devices and their connection subscriptions.
    let mut watch = Watch::default();
    let bt_tx = std::sync::Mutex::new(tx.clone());
    let on_bt_change = std::sync::Arc::new(move || {
        let _ = bt_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(Command::Refresh);
    });
    let on_bt_change = move || on_bt_change();

    while let Ok(cmd) = rx.recv() {
        match cmd {
            Command::Stop => break,
            Command::Toggle(Which::Hotspot) => toggle_hotspot(),
            Command::Toggle(which) => {
                let kind = match which {
                    Which::Wifi => RadioKind::WiFi,
                    Which::Bluetooth => RadioKind::Bluetooth,
                    Which::Hotspot => continue,
                };
                if let Some(r) = find(&radios, kind) {
                    let next = if r.State().ok() == Some(RadioState::On) {
                        RadioState::Off
                    } else {
                        RadioState::On
                    };
                    if let Err(e) = r.SetStateAsync(next).and_then(|op| op.join()) {
                        eprintln!("wimac-bar: radio toggle failed: {e}");
                    }
                }
            }
            Command::Refresh => {}
        }
        let bt_on = find(&radios, RadioKind::Bluetooth).and_then(|r| r.State().ok())
            == Some(RadioState::On);
        let devices = if bt_on {
            watch.refresh(&on_bt_change)
        } else {
            watch.clear();
            Vec::new()
        };
        let snap = read(&radios, devices);
        let changed = {
            let mut cur = state.lock().unwrap_or_else(|p| p.into_inner());
            let changed = *cur != snap;
            *cur = snap;
            changed
        };
        if changed {
            post(ui_thread);
        }
    }
    for (r, t) in tokens {
        let _ = r.RemoveStateChanged(t);
    }
    drop(watch);
    drop(radios);
    // SAFETY: balances CoInitializeEx above; all WinRT objects are dropped.
    unsafe { CoUninitialize() };
}
