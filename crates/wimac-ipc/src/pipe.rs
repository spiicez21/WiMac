//! A framed, overlapped named pipe restricted to the current user.
//!
//! The server side (WiMac) creates `\\.\pipe\WiMac.<instance>.module.<id>`:
//! - with a DACL granting access only to the current user and SYSTEM (a
//!   named pipe's default DACL would let everyone read),
//! - rejecting remote clients,
//! - allowing exactly one instance;
//!
//! then checks that the connecting process is the one it started.
//!
//! I/O is overlapped, so one thread can block reading while another writes.

use std::time::Duration;

use serde::Serialize;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
    HLOCAL, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcessToken, WaitForSingleObject,
};
use windows_core::{HSTRING, PWSTR};

use crate::{Envelope, IpcError, decode, encode, frame_len};

fn io(e: windows_core::Error) -> IpcError {
    IpcError::Io(e.message())
}

/// Pure: the pipe name for module `id` of a WiMac instance.
pub fn pipe_name(instance: &str, id: &str) -> String {
    format!(r"\\.\pipe\{instance}.module.{id}")
}

/// Pure: the security descriptor (SDDL) for a pipe only `user_sid` and
/// SYSTEM can open. `P` protects it from inherited entries.
pub fn sddl_for(user_sid: &str) -> String {
    format!("D:P(A;;GA;;;SY)(A;;GA;;;{user_sid})")
}

/// The current user's SID as a string (`S-1-5-21-…`).
fn current_user_sid() -> Result<String, IpcError> {
    // SAFETY: token handle and buffers are owned here and released before
    // returning; TOKEN_USER is read only within the filled buffer.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(io)?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        let mut buf = vec![0u8; needed as usize];
        let got = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        got.map_err(io)?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).map_err(io)?;
        let text = s.to_string().map_err(|e| IpcError::Io(e.to_string()));
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        text
    }
}

/// One end of a module pipe.
pub struct Pipe {
    handle: HANDLE,
}

// SAFETY: a pipe handle is a kernel object usable from any thread; all I/O
// here is overlapped with a per-call event, so concurrent read and write are
// allowed by the OS.
unsafe impl Send for Pipe {}
// SAFETY: as above; no Rust-side mutable state is shared.
unsafe impl Sync for Pipe {}

impl Pipe {
    /// Create the server end, accessible to the current user only.
    pub fn server(name: &str) -> Result<Self, IpcError> {
        let sddl = HSTRING::from(sddl_for(&current_user_sid()?));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid SDDL string and out-pointer; `sd` is freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .map_err(io)?;
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        // SAFETY: valid name and attributes for the duration of the call.
        let handle = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                crate::MAX_FRAME as u32 + 4,
                crate::MAX_FRAME as u32 + 4,
                0,
                Some(&sa),
            )
        };
        // SAFETY: the descriptor was allocated by the conversion above.
        let _ = unsafe { LocalFree(Some(HLOCAL(sd.0))) };
        if handle.is_invalid() {
            return Err(IpcError::Io(windows_core::Error::from_thread().message()));
        }
        Ok(Self { handle })
    }

    /// Open the client end (used by modules).
    pub fn client(name: &str) -> Result<Self, IpcError> {
        // SAFETY: valid name; the handle is owned by the returned Pipe.
        let handle = unsafe {
            CreateFileW(
                &HSTRING::from(name),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map_err(io)?;
        Ok(Self { handle })
    }

    /// Wait up to `timeout` for the client; returns its process id.
    pub fn accept(&self, timeout: Duration) -> Result<u32, IpcError> {
        let ev = Event::new()?;
        let mut ov = OVERLAPPED {
            hEvent: ev.0,
            ..Default::default()
        };
        // SAFETY: `ov` and its event outlive the operation (we wait or cancel below).
        unsafe {
            match ConnectNamedPipe(self.handle, Some(&mut ov)) {
                Ok(()) => {}
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                    if WaitForSingleObject(ev.0, timeout.as_millis() as u32) != WAIT_OBJECT_0 {
                        let _ = CancelIoEx(self.handle, Some(&ov));
                        let mut n = 0u32;
                        let _ = GetOverlappedResult(self.handle, &ov, &mut n, true);
                        return Err(IpcError::Io("module didn't connect in time".into()));
                    }
                    let mut n = 0u32;
                    GetOverlappedResult(self.handle, &ov, &mut n, false).map_err(io)?;
                }
                Err(e) => return Err(io(e)),
            }
            let mut pid = 0u32;
            GetNamedPipeClientProcessId(self.handle, &mut pid).map_err(io)?;
            Ok(pid)
        }
    }

    fn read_exact(&self, buf: &mut [u8]) -> Result<(), IpcError> {
        let mut done = 0;
        while done < buf.len() {
            let ev = Event::new()?;
            let mut ov = OVERLAPPED {
                hEvent: ev.0,
                ..Default::default()
            };
            let mut n = 0u32;
            // SAFETY: the buffer slice and `ov` live until the result is collected.
            unsafe {
                match ReadFile(self.handle, Some(&mut buf[done..]), None, Some(&mut ov)) {
                    Ok(()) => {}
                    Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
                    Err(e) => return Err(io(e)),
                }
                GetOverlappedResult(self.handle, &ov, &mut n, true).map_err(io)?;
            }
            if n == 0 {
                return Err(IpcError::Io("pipe closed".into()));
            }
            done += n as usize;
        }
        Ok(())
    }

    fn write_all(&self, buf: &[u8]) -> Result<(), IpcError> {
        let mut done = 0;
        while done < buf.len() {
            let ev = Event::new()?;
            let mut ov = OVERLAPPED {
                hEvent: ev.0,
                ..Default::default()
            };
            let mut n = 0u32;
            // SAFETY: the buffer slice and `ov` live until the result is collected.
            unsafe {
                match WriteFile(self.handle, Some(&buf[done..]), None, Some(&mut ov)) {
                    Ok(()) => {}
                    Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
                    Err(e) => return Err(io(e)),
                }
                GetOverlappedResult(self.handle, &ov, &mut n, true).map_err(io)?;
            }
            if n == 0 {
                return Err(IpcError::Io("pipe closed".into()));
            }
            done += n as usize;
        }
        Ok(())
    }

    /// Read and decode one frame (blocks until a frame arrives).
    pub fn read<T: for<'de> serde::Deserialize<'de>>(&self) -> Result<Envelope<T>, IpcError> {
        let mut header = [0u8; 4];
        self.read_exact(&mut header)?;
        let mut body = vec![0u8; frame_len(header)?];
        self.read_exact(&mut body)?;
        decode(&body)
    }

    /// Encode and send one frame.
    pub fn send<T: Serialize>(&self, id: u64, msg: &T) -> Result<(), IpcError> {
        self.write_all(&encode(id, msg)?)
    }

    /// Cancel pending I/O so a blocked `read` returns (used on shutdown).
    pub fn cancel(&self) {
        // SAFETY: cancels I/O on our own handle; harmless if none is pending.
        let _ = unsafe { CancelIoEx(self.handle, None) };
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: we own the handle and close it once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// A manual-reset event for one overlapped call.
struct Event(HANDLE);

impl Event {
    fn new() -> Result<Self, IpcError> {
        // SAFETY: unnamed event, closed in Drop.
        unsafe { CreateEventW(None, true, false, None) }
            .map(Self)
            .map_err(io)
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: our own handle, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ToHost, ToModule};

    #[test]
    fn names_and_descriptor() {
        assert_eq!(
            pipe_name("WiMac.ab12", "pomodoro"),
            r"\\.\pipe\WiMac.ab12.module.pomodoro"
        );
        assert_eq!(
            sddl_for("S-1-5-21-1"),
            "D:P(A;;GA;;;SY)(A;;GA;;;S-1-5-21-1)"
        );
        assert!(current_user_sid().is_ok_and(|s| s.starts_with("S-1-")));
    }

    #[test]
    fn server_and_client_exchange_frames() {
        let name = pipe_name(&format!("WiMacTest{}", std::process::id()), "t");
        let server = Pipe::server(&name).expect("server");
        let name2 = name.clone();
        let client = std::thread::spawn(move || {
            let c = Pipe::client(&name2).expect("client");
            c.send(
                1,
                &ToHost::ItemSet {
                    key: "k".into(),
                    text: "Hi".into(),
                    tooltip: None,
                },
            )
            .expect("send");
            let reply: Envelope<ToModule> = c.read().expect("read");
            reply.msg
        });
        let pid = server.accept(Duration::from_secs(5)).expect("accept");
        assert_eq!(pid, std::process::id(), "client is this process");
        let got: Envelope<ToHost> = server.read().expect("read");
        assert!(matches!(got.msg, ToHost::ItemSet { .. }));
        server
            .send(2, &ToModule::Click { key: "k".into() })
            .expect("send");
        assert_eq!(
            client.join().expect("join"),
            ToModule::Click { key: "k".into() }
        );
    }

    #[test]
    fn second_server_instance_is_refused() {
        let name = pipe_name(&format!("WiMacTest{}", std::process::id()), "dup");
        let _first = Pipe::server(&name).expect("first");
        assert!(Pipe::server(&name).is_err(), "FIRST_PIPE_INSTANCE");
    }
}
