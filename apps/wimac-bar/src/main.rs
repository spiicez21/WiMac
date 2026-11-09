//! WiMac top bar: a translucent bar along the top of every display showing the
//! WiMac mark and the date and time. See `docs/M2_PLAN.md` for the visual spec.
//!
//! Event-driven: wakes once per minute (aligned) and on display, DPI, theme or
//! clock changes. Closing it changes nothing on the desktop.
//!
//! Flags: `--data-dir <path>` (reads `config.toml` there; never writes it) and
//! `--exit-after-secs <n>` for tests and measurement.

#[cfg(windows)]
mod appbar;
#[cfg(windows)]
mod bar;
#[cfg(windows)]
mod clock;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
mod status;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod uia;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match app::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wimac-bar: fatal: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("wimac-bar only runs on Windows");
}

#[cfg(windows)]
mod app {
    use std::path::PathBuf;
    use std::time::Instant;

    use wimac_config::Config;
    use wimac_core::paths::Paths;
    use wimac_platform::DisplayProvider;
    use wimac_platform::win::{Win32DisplayProvider, enable_per_monitor_dpi_awareness};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, KillTimer, MSG, SetTimer, TranslateMessage, WM_TIMER,
    };
    use windows_core::Result;

    use crate::bar::{self, Bar, WM_APP_REBUILD, WM_APP_REDRAW};
    use crate::gfx::Gfx;
    use crate::status::{StatusSources, WM_APP_STATUS};
    use crate::{clock, theme};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::System::Threading::GetCurrentThreadId;

    struct Args {
        data_dir: Option<PathBuf>,
        exit_after_secs: Option<u32>,
    }

    fn parse_args() -> Args {
        let v: Vec<String> = std::env::args().collect();
        let get = |flag: &str| v.iter().position(|a| a == flag).and_then(|i| v.get(i + 1));
        Args {
            data_dir: get("--data-dir").map(PathBuf::from),
            exit_after_secs: get("--exit-after-secs").and_then(|s| s.parse().ok()),
        }
    }

    /// Read config without ever writing it (the core owns recovery).
    fn read_config(data_dir: Option<PathBuf>) -> Config {
        let paths = match data_dir
            .map(Paths::at)
            .map(Ok)
            .unwrap_or_else(Paths::user_default)
        {
            Ok(p) => p,
            Err(_) => return Config::default(),
        };
        std::fs::read_to_string(paths.config_file())
            .ok()
            .and_then(|t| wimac_config::parse(&t).ok())
            .unwrap_or_default()
    }

    fn to_error(e: impl std::fmt::Display) -> windows_core::Error {
        windows_core::Error::new(windows_core::HRESULT(-1), e.to_string())
    }

    fn build(gfx: &Gfx, config: &Config, sources: &StatusSources) -> Result<Vec<Bar>> {
        let displays = Win32DisplayProvider.displays().map_err(to_error)?;
        let mode = theme::resolve(config.appearance.theme, theme::system_uses_light_theme());
        let palette = theme::palette(mode);
        let mut bars = Vec::with_capacity(displays.len());
        for d in &displays {
            bars.push(Bar::new(gfx, d, mode, palette)?);
        }
        draw_all(gfx, &bars, sources)?;
        Ok(bars)
    }

    fn draw_all(gfx: &Gfx, bars: &[Bar], sources: &StatusSources) -> Result<()> {
        let status = sources.read();
        let (date, time) = clock::now_text();
        for b in bars {
            b.draw(gfx, &date, &time, &status)?;
        }
        gfx.commit()
    }

    /// Runs the message loop until quit or until `--exit-after-secs` passes.
    pub fn run() -> Result<()> {
        let start = Instant::now();
        let args = parse_args();
        let config = read_config(args.data_dir.clone());
        enable_per_monitor_dpi_awareness();
        // SAFETY: querying the current module handle has no preconditions.
        let hinst = unsafe { GetModuleHandleW(None)? };
        bar::register_class(hinst.into())?;
        // SAFETY: first COM use on this (UI) thread; STA for the audio callback
        // registration. Balanced implicitly at process exit.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        // SAFETY: no preconditions.
        let sources = StatusSources::start(unsafe { GetCurrentThreadId() });
        let gfx = Gfx::new()?;
        let mut bars = build(&gfx, &config, &sources)?;
        eprintln!(
            "wimac-bar: {} bar(s), first frame in {:.1} ms",
            bars.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );

        // Thread timers (null HWND); SetTimer ignores the id and returns a new one.
        // SAFETY: plain timer creation on this thread, no callback.
        let mut clock_timer = unsafe { SetTimer(None, 0, clock::ms_to_next_minute(), None) };
        let exit_timer = args
            .exit_after_secs
            // SAFETY: as above.
            .map(|s| unsafe { SetTimer(None, 0, s.saturating_mul(1000), None) })
            .unwrap_or(0);

        let mut msg = MSG::default();
        // SAFETY: standard Win32 message loop on the thread that owns the windows.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            if msg.hwnd.is_invalid() {
                match msg.message {
                    WM_TIMER if msg.wParam.0 == clock_timer => {
                        // SAFETY: killing and re-arming our own thread timer.
                        unsafe {
                            let _ = KillTimer(None, clock_timer);
                            clock_timer = SetTimer(None, 0, clock::ms_to_next_minute(), None);
                        }
                        draw_all(&gfx, &bars, &sources)?;
                        continue;
                    }
                    WM_TIMER if exit_timer != 0 && msg.wParam.0 == exit_timer => break,
                    WM_APP_REDRAW | WM_APP_STATUS => {
                        draw_all(&gfx, &bars, &sources)?;
                        continue;
                    }
                    WM_APP_REBUILD => {
                        bars.clear();
                        bars = build(&gfx, &config, &sources)?;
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
