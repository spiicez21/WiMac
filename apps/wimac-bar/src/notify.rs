//! New Windows notifications for the island, through the documented WinRT
//! `UserNotificationListener` (access is granted per user in Windows'
//! notification privacy settings).
//!
//! A worker thread (MTA) subscribes to `NotificationChanged`, diffs the
//! current toast list against the ids it has seen, and queues only *new*
//! notifications (ones present at startup are not replayed). If the event is
//! unavailable (always, for an unpackaged app) it re-reads the list when a
//! toast pop-up appears on screen (a `SetWinEventHook` show event from the
//! shell's notification host), plus a slow safety re-read every
//! [`FALLBACK_POLL`]. Re-reading is costly (~250 ms with ~100 notifications in
//! the Action Center), so it is never done on a short timer.
//! Notification text is personal data: it is shown, never logged.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use std::sync::atomic::{AtomicU32, Ordering};
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{
    KnownNotificationBindings, NotificationKinds, UserNotification,
    UserNotificationChangedEventArgs,
};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, GetClassNameW, GetWindowThreadProcessId,
    OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

/// Thread message: a new notification was queued.
pub const WM_APP_NOTIF: u32 = WM_APP + 16;
/// Thread message: a toast pop-up may have appeared; call [`Notifications::poke`].
pub const WM_APP_TOAST: u32 = WM_APP + 20;
/// Re-read interval while the user is active, when the change event is
/// unavailable. Each read costs ~250 ms of CPU with ~100 notifications.
pub const FALLBACK_POLL: Duration = Duration::from_secs(15);
/// Re-read interval once there has been no input for [`AWAY_AFTER`].
pub const AWAY_POLL: Duration = Duration::from_secs(60);
/// No keyboard or mouse input for this long counts as away.
pub const AWAY_AFTER: Duration = Duration::from_secs(60);

/// Pure: re-read interval for how long the user has been idle.
pub fn poll_interval(idle: Duration) -> Duration {
    if idle >= AWAY_AFTER {
        AWAY_POLL
    } else {
        FALLBACK_POLL
    }
}

/// Time since the last keyboard or mouse input in this session.
fn user_idle() -> Duration {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: valid, sized out-struct.
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return Duration::ZERO;
    }
    // SAFETY: no preconditions.
    let now = unsafe { GetTickCount() };
    // Both are 32-bit tick counts; wrapping_sub handles the 49-day wrap.
    Duration::from_millis(u64::from(now.wrapping_sub(info.dwTime)))
}

/// After a pop-up, re-read once more after this delay in case the
/// notification list was updated after the pop-up appeared.
const RETRY: Duration = Duration::from_millis(1500);

/// UI thread receiving [`WM_APP_TOAST`] (0 = none). One watcher at a time.
static TOAST_UI: AtomicU32 = AtomicU32::new(0);

/// Pure: is this a pop-up from the shell's notification host?
pub fn is_toast_host(class: &str, exe: &str) -> bool {
    class == "Windows.UI.Core.CoreWindow"
        && std::path::Path::new(exe)
            .file_name()
            .is_some_and(|f| f.eq_ignore_ascii_case("ShellExperienceHost.exe"))
}

unsafe extern "system" fn on_show(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || hwnd.is_invalid() {
        return;
    }
    let mut buf = [0u16; 64];
    // SAFETY: valid buffer; a stale handle just returns 0.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    let class = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    // WIMAC_TOAST_DEBUG=1 prints the class and program (never titles or
    // text) of every window that appears, to identify the toast host.
    let debug = std::env::var_os("WIMAC_TOAST_DEBUG").is_some();
    if class != "Windows.UI.Core.CoreWindow" && !debug {
        return;
    }
    let mut pid = 0u32;
    // SAFETY: valid out-pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let exe = crate::audio::process_path(pid).unwrap_or_default();
    if debug {
        let name = std::path::Path::new(&exe)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let what = if event == EVENT_OBJECT_SHOW {
            "shown"
        } else {
            "uncloaked"
        };
        eprintln!("toast-debug: {what} class={class:?} exe={name:?}");
    }
    let ui = TOAST_UI.load(Ordering::Relaxed);
    if ui != 0 && is_toast_host(&class, &exe) {
        // SAFETY: plain message to the UI thread.
        let _ = unsafe { PostThreadMessageW(ui, WM_APP_TOAST, WPARAM(0), LPARAM(0)) };
    }
}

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
    hooks: Vec<HWINEVENTHOOK>,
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
        TOAST_UI.store(ui_thread, Ordering::Relaxed);
        // SAFETY: out-of-context hook (no injection) delivered to this, the UI,
        // thread's message loop; removed in Drop on the same thread.
        // Windows 11 keeps toast windows alive and cloaks/uncloaks them, so
        // both "shown" and "uncloaked" count. Two narrow hooks rather than one
        // range, which would also deliver frequent location/name changes.
        let hooks = [EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED]
            .into_iter()
            .map(|e| unsafe {
                SetWinEventHook(
                    e,
                    e,
                    None,
                    Some(on_show),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            })
            .filter(|h| !h.is_invalid())
            .collect();
        Self {
            tx,
            queue,
            worker,
            hooks,
        }
    }

    /// A toast pop-up appeared: re-read the notification list now.
    pub fn poke(&self) {
        let _ = self.tx.send(Msg::Changed);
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
        for h in self.hooks.drain(..) {
            // SAFETY: our own hook, installed on this thread.
            let _ = unsafe { UnhookWinEvent(h) };
        }
        TOAST_UI.store(0, Ordering::Relaxed);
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
        let mut retry = false;
        loop {
            let msg = if token.is_some() {
                rx.recv().ok()
            } else {
                let wait = if retry {
                    RETRY
                } else {
                    poll_interval(user_idle())
                };
                match rx.recv_timeout(wait) {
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
            // A pop-up whose notification wasn't listed yet: look once more.
            let found_new = ids.iter().any(|id| !seen.contains(id));
            retry = !retry && !found_new;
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
    fn checks_less_often_when_the_user_is_away() {
        assert_eq!(poll_interval(Duration::ZERO), FALLBACK_POLL);
        assert_eq!(poll_interval(Duration::from_secs(59)), FALLBACK_POLL);
        assert_eq!(poll_interval(AWAY_AFTER), AWAY_POLL);
        assert_eq!(poll_interval(Duration::from_secs(3600)), AWAY_POLL);
    }

    #[test]
    fn only_shell_notification_host_counts_as_toast() {
        let host =
            "C:/Windows/SystemApps/ShellExperienceHost_cw5n1h2txyewy/ShellExperienceHost.exe";
        assert!(is_toast_host("Windows.UI.Core.CoreWindow", host));
        assert!(!is_toast_host(
            "Windows.UI.Core.CoreWindow",
            "C:/x/StartMenuExperienceHost.exe"
        ));
        assert!(!is_toast_host("Chrome_WidgetWin_1", host));
    }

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
