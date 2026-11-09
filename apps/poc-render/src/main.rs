//! M0 rendering proof of concept. **Throwaway code, not product code.**
//!
//! Shows a translucent strip along the top of every monitor, drawn with
//! DirectComposition + Direct2D/DirectWrite, with a DWM system backdrop, a clock
//! that wakes once per minute, a minimal UI Automation provider, and rebuilds on
//! display/DPI changes. Press Esc (with the strip focused) or Alt+F4 to quit, or
//! pass `--exit-after-secs N` for automated measurement runs.
//!
//! It does not register as an app bar, change startup settings, or touch the
//! shell. Closing it leaves the desktop exactly as it was.

#[cfg(windows)]
mod bar;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
mod uia;

#[cfg(windows)]
fn main() {
    if let Err(e) = app::run(app::parse_exit_after()) {
        eprintln!("poc-render: fatal: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("poc-render only runs on Windows");
}

#[cfg(windows)]
mod app {
    use std::time::Instant;

    use wimac_platform::DisplayProvider;
    use wimac_platform::win::{Win32DisplayProvider, enable_per_monitor_dpi_awareness};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, KillTimer, MSG, SetTimer, TranslateMessage, WM_TIMER,
    };
    use windows_core::Result;

    use crate::bar::{self, Bar, WM_APP_REBUILD};
    use crate::gfx::Gfx;

    /// Reads `--exit-after-secs N` from the command line.
    pub fn parse_exit_after() -> Option<u32> {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--exit-after-secs")
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse().ok())
    }

    fn clock_text() -> String {
        // SAFETY: GetLocalTime has no preconditions.
        let t = unsafe { GetLocalTime() };
        format!("{:02}:{:02}", t.wHour, t.wMinute)
    }

    /// Milliseconds until the next wall-clock minute, plus a small margin.
    fn ms_to_next_minute() -> u32 {
        // SAFETY: GetLocalTime has no preconditions.
        let t = unsafe { GetLocalTime() };
        let elapsed = u32::from(t.wSecond) * 1000 + u32::from(t.wMilliseconds);
        60_000u32.saturating_sub(elapsed) + 20
    }

    fn build(gfx: &Gfx) -> Result<Vec<Bar>> {
        let displays = Win32DisplayProvider
            .displays()
            .map_err(|e| windows_core::Error::new(windows_core::HRESULT(-1), e.to_string()))?;
        let text = clock_text();
        let mut bars = Vec::with_capacity(displays.len());
        for d in &displays {
            let b = Bar::new(gfx, d)?;
            b.draw(gfx, &text)?;
            bars.push(b);
        }
        gfx.commit()?;
        Ok(bars)
    }

    /// Runs the message loop until quit or until `exit_after` seconds pass.
    pub fn run(exit_after: Option<u32>) -> Result<()> {
        let start = Instant::now();
        enable_per_monitor_dpi_awareness();
        // SAFETY: querying the current module handle has no preconditions.
        let hinst = unsafe { GetModuleHandleW(None)? };
        bar::register_class(hinst.into())?;
        let gfx = Gfx::new()?;
        let mut bars = build(&gfx)?;
        eprintln!(
            "poc-render: {} bar(s), first frame committed in {:.1} ms",
            bars.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );

        // Thread timers (null HWND); SetTimer ignores the id and returns a new one.
        // SAFETY: plain timer creation on this thread, no callback.
        let mut clock_timer = unsafe { SetTimer(None, 0, ms_to_next_minute(), None) };
        let exit_timer = exit_after
            // SAFETY: as above.
            .map(|s| unsafe { SetTimer(None, 0, s.saturating_mul(1000), None) })
            .unwrap_or(0);

        let mut msg = MSG::default();
        // SAFETY: standard Win32 message loop on the thread that owns the windows.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            if msg.hwnd == HWND::default() {
                match msg.message {
                    WM_TIMER if msg.wParam.0 == clock_timer => {
                        // SAFETY: killing our own thread timer.
                        let _ = unsafe { KillTimer(None, clock_timer) };
                        let text = clock_text();
                        for b in &bars {
                            b.draw(&gfx, &text)?;
                        }
                        gfx.commit()?;
                        // SAFETY: as above.
                        clock_timer = unsafe { SetTimer(None, 0, ms_to_next_minute(), None) };
                        continue;
                    }
                    WM_TIMER if exit_timer != 0 && msg.wParam.0 == exit_timer => break,
                    WM_APP_REBUILD => {
                        bars.clear();
                        bars = build(&gfx)?;
                        eprintln!("poc-render: rebuilt for display/DPI change");
                        continue;
                    }
                    _ => {}
                }
            }
            // SAFETY: dispatching a message retrieved by GetMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}
