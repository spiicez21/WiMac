//! Named auto-reset events used as a minimal per-user control channel
//! (`wimac --quit`, `wimac --restart`) until full named-pipe IPC exists.

use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent};
use windows::core::HSTRING;

use crate::PlatformError;

/// An owned named event handle.
#[derive(Debug)]
pub struct NamedEvent {
    handle: HANDLE,
}

// SAFETY: event handles are process-wide kernel objects without thread affinity.
unsafe impl Send for NamedEvent {}

impl NamedEvent {
    /// Create (or open, if it already exists) an auto-reset, non-signalled event.
    ///
    /// Default security applies: only the creating user, SYSTEM and
    /// administrators can open it. Use a `Local\` name for per-session scope.
    pub fn create(name: &str) -> Result<Self, PlatformError> {
        let wide = HSTRING::from(name);
        // SAFETY: default security, auto-reset, initially non-signalled; the
        // name outlives the call.
        let handle =
            unsafe { CreateEventW(None, false, false, &wide) }.map_err(|e| PlatformError::Api {
                api: "CreateEventW",
                code: e.code().0,
            })?;
        Ok(Self { handle })
    }

    /// Raw handle for waiting. Valid while `self` lives.
    pub fn raw(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for NamedEvent {
    fn drop(&mut self) {
        // SAFETY: we own the handle and close it once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Signal an existing named event. Returns `Ok(false)` if nobody created it.
pub fn signal_named_event(name: &str) -> Result<bool, PlatformError> {
    let wide = HSTRING::from(name);
    // SAFETY: requests only the right to set the event; the name outlives the call.
    let handle = match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &wide) } {
        Ok(h) => h,
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(false),
        Err(e) => {
            return Err(PlatformError::Api {
                api: "OpenEventW",
                code: e.code().0,
            });
        }
    };
    // SAFETY: valid handle opened above with EVENT_MODIFY_STATE; closed once.
    let result = unsafe { SetEvent(handle) };
    // SAFETY: as above.
    let _ = unsafe { CloseHandle(handle) };
    result.map(|()| true).map_err(|e| PlatformError::Api {
        api: "SetEvent",
        code: e.code().0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;

    #[test]
    fn signal_reaches_creator_and_missing_event_is_reported() {
        let name = format!("Local\\WiMac.Test.Event.{}", std::process::id());
        assert!(!signal_named_event(&name).expect("api"), "not created yet");
        let ev = NamedEvent::create(&name).expect("create");
        assert!(signal_named_event(&name).expect("api"));
        // SAFETY: valid handle owned by `ev`.
        assert_eq!(unsafe { WaitForSingleObject(ev.raw(), 0) }, WAIT_OBJECT_0);
        // Auto-reset: consumed by the wait above.
        // SAFETY: as above.
        assert_ne!(unsafe { WaitForSingleObject(ev.raw(), 0) }, WAIT_OBJECT_0);
    }
}
