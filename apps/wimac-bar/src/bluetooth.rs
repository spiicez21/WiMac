//! Paired Bluetooth devices (classic and LE) with live connection status,
//! through the documented WinRT `Windows.Devices.Bluetooth` and
//! `Windows.Devices.Enumeration` APIs. Runs on the radio worker (MTA) thread.

use windows::Devices::Bluetooth::{
    BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice, BluetoothMajorClass,
};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Foundation::TypedEventHandler;
use windows_core::{HSTRING, IInspectable};

/// Broad device type, for the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    /// Headphones, speakers.
    Audio,
    /// Keyboards, mice, controllers.
    Input,
    /// Phones.
    Phone,
    /// PCs.
    Computer,
    /// Anything else (including most LE devices).
    Other,
}

/// One paired device as shown in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDevice {
    /// Friendly name.
    pub name: String,
    /// Currently connected.
    pub connected: bool,
    /// Icon category.
    pub kind: DeviceKind,
}

/// Segoe Fluent Icons glyph for a device kind.
pub fn glyph(kind: DeviceKind) -> char {
    match kind {
        DeviceKind::Audio => '\u{E7F6}',
        DeviceKind::Input => '\u{E765}',
        DeviceKind::Phone => '\u{E8EA}',
        DeviceKind::Computer => '\u{E7F8}',
        DeviceKind::Other => '\u{E702}',
    }
}

/// Pure: map a classic major device class.
pub fn kind_of(major: BluetoothMajorClass) -> DeviceKind {
    match major {
        BluetoothMajorClass::AudioVideo => DeviceKind::Audio,
        BluetoothMajorClass::Peripheral => DeviceKind::Input,
        BluetoothMajorClass::Phone => DeviceKind::Phone,
        BluetoothMajorClass::Computer => DeviceKind::Computer,
        _ => DeviceKind::Other,
    }
}

/// Pure: connected first, then by name; drop unnamed entries and duplicates
/// (a dual-mode device can appear as both classic and LE).
pub fn tidy(mut v: Vec<BtDevice>) -> Vec<BtDevice> {
    v.retain(|d| !d.name.trim().is_empty());
    v.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let mut out: Vec<BtDevice> = Vec::new();
    for d in v {
        if !out.iter().any(|o| o.name == d.name) {
            out.push(d);
        }
    }
    out
}

/// Holds device objects and their status subscriptions between refreshes.
#[derive(Default)]
pub struct Watch {
    ids: Vec<String>,
    classic: Vec<(BluetoothDevice, i64)>,
    le: Vec<(BluetoothLEDevice, i64)>,
}

fn paired_ids(selector: windows_core::Result<HSTRING>) -> Vec<String> {
    selector
        .and_then(|s| DeviceInformation::FindAllAsyncAqsFilter(&s))
        .and_then(|op| op.join())
        .map(|c| {
            c.into_iter()
                .filter_map(|d| d.Id().ok().map(|i| i.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

impl Watch {
    /// Re-enumerate paired devices (re-subscribing only if the set changed)
    /// and return their current state. `on_change` runs on a WinRT thread
    /// when any device connects or disconnects.
    pub fn refresh(
        &mut self,
        on_change: &(impl Fn() + Clone + Send + Sync + 'static),
    ) -> Vec<BtDevice> {
        let classic_ids = paired_ids(BluetoothDevice::GetDeviceSelectorFromPairingState(true));
        let le_ids = paired_ids(BluetoothLEDevice::GetDeviceSelectorFromPairingState(true));
        let ids: Vec<String> = classic_ids.iter().chain(le_ids.iter()).cloned().collect();
        if ids != self.ids {
            self.clear();
            for id in &classic_ids {
                if let Ok(d) = BluetoothDevice::FromIdAsync(&HSTRING::from(id.as_str()))
                    .and_then(|op| op.join())
                {
                    let f = on_change.clone();
                    let h = TypedEventHandler::<BluetoothDevice, IInspectable>::new(move |_, _| {
                        f();
                        Ok(())
                    });
                    let token = d.ConnectionStatusChanged(&h).unwrap_or(0);
                    self.classic.push((d, token));
                }
            }
            for id in &le_ids {
                if let Ok(d) = BluetoothLEDevice::FromIdAsync(&HSTRING::from(id.as_str()))
                    .and_then(|op| op.join())
                {
                    let f = on_change.clone();
                    let h =
                        TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |_, _| {
                            f();
                            Ok(())
                        });
                    let token = d.ConnectionStatusChanged(&h).unwrap_or(0);
                    self.le.push((d, token));
                }
            }
            self.ids = ids;
        }
        let connected = |s: windows_core::Result<BluetoothConnectionStatus>| {
            s.ok() == Some(BluetoothConnectionStatus::Connected)
        };
        let classic = self.classic.iter().map(|(d, _)| BtDevice {
            name: d.Name().map(|n| n.to_string()).unwrap_or_default(),
            connected: connected(d.ConnectionStatus()),
            kind: d
                .ClassOfDevice()
                .and_then(|c| c.MajorClass())
                .map(kind_of)
                .unwrap_or(DeviceKind::Other),
        });
        let le = self.le.iter().map(|(d, _)| BtDevice {
            name: d.Name().map(|n| n.to_string()).unwrap_or_default(),
            connected: connected(d.ConnectionStatus()),
            kind: DeviceKind::Other,
        });
        tidy(classic.chain(le).collect())
    }

    /// Unsubscribe and release all device objects.
    pub fn clear(&mut self) {
        for (d, t) in self.classic.drain(..) {
            if t != 0 {
                let _ = d.RemoveConnectionStatusChanged(t);
            }
        }
        for (d, t) in self.le.drain(..) {
            if t != 0 {
                let _ = d.RemoveConnectionStatusChanged(t);
            }
        }
        self.ids.clear();
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, connected: bool) -> BtDevice {
        BtDevice {
            name: name.into(),
            connected,
            kind: DeviceKind::Other,
        }
    }

    #[test]
    fn tidy_orders_dedupes_and_drops_unnamed() {
        let out = tidy(vec![
            dev("zeta", false),
            dev("Buds", true),
            dev(" ", false),
            dev("alpha", false),
            dev("Buds", false),
        ]);
        let v: Vec<_> = out.iter().map(|d| (d.name.as_str(), d.connected)).collect();
        assert_eq!(v, [("Buds", true), ("alpha", false), ("zeta", false)]);
    }

    #[test]
    fn classic_classes_map_to_icons() {
        assert_eq!(kind_of(BluetoothMajorClass::AudioVideo), DeviceKind::Audio);
        assert_eq!(kind_of(BluetoothMajorClass::Peripheral), DeviceKind::Input);
        assert_eq!(kind_of(BluetoothMajorClass::Toy), DeviceKind::Other);
        assert_ne!(glyph(DeviceKind::Audio), glyph(DeviceKind::Other));
    }
}
