//! New Windows notifications for the island, through the documented WinRT
//! `UserNotificationListener` (access is granted per user in Windows'
//! notification privacy settings).
//!
//! A worker thread (MTA) subscribes to `NotificationChanged`, diffs the
//! current toast list against the ids it has seen, and queues only *new*
//! notifications (ones present at startup are not replayed). If the event is
//! unavailable it falls back to re-reading the list every [`FALLBACK_POLL`].
//! Notification text is personal data: it is shown, never logged.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{
    KnownNotificationBindings, NotificationKinds, UserNotification,
    UserNotificationChangedEventArgs,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

/// Thread message: a new notification was queued.
pub const WM_APP_NOTIF: u32 = WM_APP + 16;
/// Re-read interval used only when the change event is unavailable.
pub const FALLBACK_POLL: Duration = Duration::from_secs(3);

/// A notification as shown in the island.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notif {
    /// App display name, e.g. "Discord".
    pub app: String,
    /// AppUserModelID of the app (for its icon).
    pub aumid: String,
    /// First line (usually the title or sender).
    pub title: String,
    /// Remaining lines joined.
    pub body: String,
}

/// Pure: split toast text lines into (title, body).
pub fn split_text(lines: &[String]) -> (String, String) {
    let mut it = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty());
    let title = it.next().unwrap_or_default().to_string();
    let body = it.collect::<Vec<_>>().join(" ");
    (title, body)
}

enum Msg {
    Changed,
    Stop,
}

/// Handle to the notification worker. Dropping it stops the thread.
pub struct Notifications {
    tx: Sender<Msg>,
    queue: Arc<Mutex<VecDeque<Notif>>>,
    worker: Option<JoinHandle<()>>,
}

impl Notifications {
    /// Start the worker; it posts [`WM_APP_NOTIF`] to `ui_thread` for each
    /// new notification.
    pub fn start(ui_thread: u32) -> Self {
        let (tx, rx) = channel();
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let shared = queue.clone();
        let changed = tx.clone();
        let worker = std::thread::Builder::new()
            .name("wimac-notify".into())
            .spawn(move || worker(rx, changed, shared, ui_thread))
            .ok();
        Self { tx, queue, worker }
    }

    /// Take the oldest queued notification.
    pub fn next(&self) -> Option<Notif> {
        self.queue
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn to_notif(n: &UserNotification) -> Option<Notif> {
    let info = n.AppInfo().ok()?;
    let app = info
        .DisplayInfo()
        .and_then(|d| d.DisplayName())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let aumid = info
        .AppUserModelId()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let binding = n
        .Notification()
        .ok()?
        .Visual()
        .ok()?
        .GetBinding(&KnownNotificationBindings::ToastGeneric().ok()?)
        .ok()?;
    let lines: Vec<String> = binding
        .GetTextElements()
        .ok()?
        .into_iter()
        .filter_map(|t| t.Text().ok().map(|s| s.to_string()))
        .collect();
    let (title, body) = split_text(&lines);
    (!title.is_empty()).then_some(Notif {
        app,
        aumid,
        title,
        body,
    })
}

fn current(listener: &UserNotificationListener) -> Vec<UserNotification> {
    listener
        .GetNotificationsAsync(NotificationKinds::Toast)
        .and_then(|op| op.join())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

fn worker(rx: Receiver<Msg>, tx: Sender<Msg>, queue: Arc<Mutex<VecDeque<Notif>>>, ui: u32) {
    // SAFETY: this thread's own apartment, balanced by CoUninitialize below.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    let profile = std::env::var_os("WIMAC_PROFILE").is_some();
    let run = || {
        let listener = UserNotificationListener::Current().ok()?;
        if listener.GetAccessStatus().ok()? != UserNotificationListenerAccessStatus::Allowed {
            eprintln!(
                "wimac-bar: notification access not granted; island will not show notifications"
            );
            return None;
        }
        // Existing notifications are history, not news.
        let mut seen: HashSet<u32> = current(&listener)
            .iter()
            .filter_map(|n| n.Id().ok())
            .collect();
        let handler =
            TypedEventHandler::<UserNotificationListener, UserNotificationChangedEventArgs>::new(
                move |_, _| {
                    let _ = tx.send(Msg::Changed);
                    Ok(())
                },
            );
        let token = listener.NotificationChanged(&handler).ok();
        if token.is_none() {
            eprintln!(
                "wimac-bar: notification events unavailable; checking every {FALLBACK_POLL:?}"
            );
        }
        loop {
            let msg = if token.is_some() {
                rx.recv().ok()
            } else {
                match rx.recv_timeout(FALLBACK_POLL) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => Some(Msg::Changed),
                    Err(RecvTimeoutError::Disconnected) => None,
                }
            };
            match msg {
                None | Some(Msg::Stop) => break,
                Some(Msg::Changed) => {}
            }
            let polled = std::time::Instant::now();
            let list = current(&listener);
            if profile {
                eprintln!(
                    "profile: notif poll    {:6.1} ms ({} items)",
                    polled.elapsed().as_secs_f64() * 1000.0,
                    list.len()
                );
            }
            let ids: HashSet<u32> = list.iter().filter_map(|n| n.Id().ok()).collect();
            for n in &list {
                if let Ok(id) = n.Id()
                    && !seen.contains(&id)
                    && let Some(notif) = to_notif(n)
                {
                    queue
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_back(notif);
                    // SAFETY: plain message to the UI thread.
                    let _ = unsafe { PostThreadMessageW(ui, WM_APP_NOTIF, WPARAM(0), LPARAM(0)) };
                }
            }
            // Forget dismissed ones so the set does not grow forever.
            seen = ids;
        }
        if let Some(t) = token {
            let _ = listener.RemoveNotificationChanged(t);
        }
        Some(())
    };
    let _ = run();
    // SAFETY: balances CoInitializeEx; all WinRT objects are dropped.
    unsafe { CoUninitialize() };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_title_and_body() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            split_text(&l(&["Alex", "See you at 6", "bring snacks"])),
            ("Alex".into(), "See you at 6 bring snacks".into())
        );
        assert_eq!(
            split_text(&l(&["  ", "Only line"])),
            ("Only line".into(), String::new())
        );
        assert_eq!(split_text(&[]), (String::new(), String::new()));
    }
}
