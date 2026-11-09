//! Single-instance guard backed by a named mutex.

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::HSTRING;

use crate::PlatformError;

/// Held for the lifetime of the process; dropping it releases the name.
#[derive(Debug)]
pub struct InstanceGuard {
    handle: HANDLE,
}

// SAFETY: a mutex HANDLE is a process-wide kernel handle with no thread
// affinity for CloseHandle; the guard never waits on or releases ownership.
unsafe impl Send for InstanceGuard {}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: we own this handle and close it exactly once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Try to become the single instance for `name`.
///
/// Returns `Ok(None)` if another process already holds it. Use a `Local\`
/// prefix to scope the name to the current logon session (per user).
pub fn acquire_instance(name: &str) -> Result<Option<InstanceGuard>, PlatformError> {
    let wide = HSTRING::from(name);
    // SAFETY: default security (creator's DACL), not initially owned; the name
    // is a valid NUL-terminated wide string kept alive for the call.
    let handle = unsafe { CreateMutexW(None, false, &wide) }.map_err(|e| PlatformError::Api {
        api: "CreateMutexW",
        code: e.code().0,
    })?;
    // SAFETY: reads this thread's last-error, set by CreateMutexW above.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let guard = InstanceGuard { handle };
    Ok(if existed { None } else { Some(guard) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_fails_until_first_drops() {
        let name = format!("Local\\WiMac.Test.{}", std::process::id());
        let first = acquire_instance(&name).expect("api").expect("first wins");
        assert!(acquire_instance(&name).expect("api").is_none());
        drop(first);
        assert!(acquire_instance(&name).expect("api").is_some());
    }
}
