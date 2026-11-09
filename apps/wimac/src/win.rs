//! Windows event loop: a hidden top-level window for session-end messages and a
//! console control handler, both funnelled into one thread message.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    SetConsoleCtrlHandler,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThreadId, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, KillTimer, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostThreadMessageW, QS_ALLINPUT,
    RegisterClassW, SetTimer, WINDOW_EX_STYLE, WM_APP, WM_ENDSESSION, WM_QUERYENDSESSION, WM_QUIT,
    WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{BOOL, w};

use wimac_core::lifecycle::ShutdownReason;

/// Thread message requesting shutdown; `wParam` encodes the reason.
const WM_APP_STOP: u32 = WM_APP + 1;

/// Core thread id, so the console handler (which Windows runs on its own
/// thread with no context argument) can post to the loop. Set once.
static CORE_THREAD: AtomicU32 = AtomicU32::new(0);
/// Set when shutdown has finished, so a console-close handler can return.
static SHUTDOWN_DONE: AtomicBool = AtomicBool::new(false);

fn encode(r: ShutdownReason) -> usize {
    match r {
        ShutdownReason::UserRequest => 0,
        ShutdownReason::ConsoleClosed => 1,
        ShutdownReason::SessionEnding => 2,
        ShutdownReason::TimeLimit => 3,
        ShutdownReason::StartupFailed => 4,
        ShutdownReason::Restart => 5,
    }
}

fn decode(v: usize) -> ShutdownReason {
    match v {
        1 => ShutdownReason::ConsoleClosed,
        2 => ShutdownReason::SessionEnding,
        3 => ShutdownReason::TimeLimit,
        4 => ShutdownReason::StartupFailed,
        5 => ShutdownReason::Restart,
        _ => ShutdownReason::UserRequest,
    }
}

fn request_stop(reason: ShutdownReason) {
    let tid = CORE_THREAD.load(Ordering::Acquire);
    if tid != 0 {
        // SAFETY: posting a plain message to the core thread; no pointers.
        let _ = unsafe { PostThreadMessageW(tid, WM_APP_STOP, WPARAM(encode(reason)), LPARAM(0)) };
    }
}

/// Mark shutdown finished (unblocks a pending console-close handler).
pub fn shutdown_complete() {
    SHUTDOWN_DONE.store(true, Ordering::Release);
}

/// Owns the hidden window and optional time-limit timer, and waits on the
/// quit/restart control events.
pub struct EventLoop {
    hwnd: HWND,
    timer: usize,
    controls: [HANDLE; 2],
}

impl EventLoop {
    /// Create the hidden window and install the console handler. `quit` and
    /// `restart` are event handles that must outlive the loop.
    pub fn new(
        exit_after_secs: Option<u32>,
        quit: HANDLE,
        restart: HANDLE,
    ) -> windows::core::Result<Self> {
        // SAFETY: no preconditions.
        CORE_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        // SAFETY: module handle of this exe; class struct fully initialised with
        // a static name; window is a hidden top-level (session-end messages are
        // only sent to top-level windows, not message-only ones).
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None)?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: w!("WiMacCoreSession"),
                ..Default::default()
            };
            RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("WiMacCoreSession"),
                w!("WiMac core"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            )?
        };
        // SAFETY: registering a static fn; it only touches atomics and posts messages.
        if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(console_handler), true) } {
            tracing::debug!(%e, "no console control handler (no console attached?)");
        }
        let timer = exit_after_secs
            // SAFETY: thread timer without callback.
            .map(|s| unsafe { SetTimer(None, 0, s.saturating_mul(1000), None) })
            .unwrap_or(0);
        Ok(Self {
            hwnd,
            timer,
            controls: [quit, restart],
        })
    }

    /// Block until something happens: a shutdown request, the supervised
    /// child process exiting, or one of our thread timers. Idle = no wakeups.
    pub fn wait(&self, child: Option<HANDLE>) -> LoopEvent {
        let mut handles = self.controls.to_vec();
        if let Some(c) = child {
            handles.push(c);
        }
        let mut msg = MSG::default();
        loop {
            // SAFETY: every handle is valid for the duration of the wait (the
            // control events are owned by the caller; the child handle by the
            // `Child` the caller keeps alive).
            let r =
                unsafe { MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT) };
            match r.0.wrapping_sub(WAIT_OBJECT_0.0) {
                0 => return LoopEvent::Stop(ShutdownReason::UserRequest),
                1 => return LoopEvent::Stop(ShutdownReason::Restart),
                2 if child.is_some() => return LoopEvent::ChildExited,
                _ => {}
            }
            // Messages are pending (or the wait failed): drain the queue.
            // SAFETY: standard message pump on the thread that owns the window.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return LoopEvent::Stop(ShutdownReason::UserRequest);
                }
                if msg.hwnd.is_invalid() {
                    match msg.message {
                        WM_APP_STOP => return LoopEvent::Stop(decode(msg.wParam.0)),
                        WM_TIMER if self.timer != 0 && msg.wParam.0 == self.timer => {
                            return LoopEvent::Stop(ShutdownReason::TimeLimit);
                        }
                        WM_TIMER => return LoopEvent::Timer(msg.wParam.0),
                        _ => {}
                    }
                }
                // SAFETY: dispatching a message retrieved above.
                unsafe { DispatchMessageW(&msg) };
            }
        }
    }

    /// Start a thread timer; returns its id.
    pub fn set_timer(&self, ms: u32) -> usize {
        // SAFETY: thread timer without callback.
        unsafe { SetTimer(None, 0, ms, None) }
    }

    /// Stop a thread timer started with [`EventLoop::set_timer`].
    pub fn kill_timer(&self, id: usize) {
        // SAFETY: killing our own thread timer.
        let _ = unsafe { KillTimer(None, id) };
    }
}

/// What woke the core's event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopEvent {
    /// Shut down for this reason.
    Stop(ShutdownReason),
    /// The supervised child process exited.
    ChildExited,
    /// A thread timer fired (id).
    Timer(usize),
}

impl Drop for EventLoop {
    fn drop(&mut self) {
        // SAFETY: we own the timer and window; handler removal is idempotent.
        unsafe {
            if self.timer != 0 {
                let _ = KillTimer(None, self.timer);
            }
            let _ = DestroyWindow(self.hwnd);
            let _ = SetConsoleCtrlHandler(Some(console_handler), false);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Never block sign-out: answer "OK to end".
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                tracing::info!("session ending");
                request_stop(ShutdownReason::SessionEnding);
            }
            LRESULT(0)
        }
        // SAFETY: default processing.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Runs on a Windows-created thread. For close/logoff/shutdown the process is
/// terminated when this returns, so wait (bounded) for a clean shutdown.
unsafe extern "system" fn console_handler(ctrl: u32) -> BOOL {
    let reason = match ctrl {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => ShutdownReason::UserRequest,
        CTRL_CLOSE_EVENT => ShutdownReason::ConsoleClosed,
        CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => ShutdownReason::SessionEnding,
        _ => return false.into(),
    };
    request_stop(reason);
    if matches!(
        ctrl,
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
    ) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while !SHUTDOWN_DONE.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    true.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reason_encoding_round_trips() {
        for r in [
            ShutdownReason::UserRequest,
            ShutdownReason::ConsoleClosed,
            ShutdownReason::SessionEnding,
            ShutdownReason::TimeLimit,
            ShutdownReason::StartupFailed,
            ShutdownReason::Restart,
        ] {
            assert_eq!(decode(encode(r)), r);
        }
    }
}
