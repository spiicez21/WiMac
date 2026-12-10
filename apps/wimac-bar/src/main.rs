//! WiMac top bar: a translucent bar along the top of every display showing the
//! WiMac mark and the date and time. See `docs/M2_PLAN.md` for the visual spec.
//!
//! Event-driven: wakes once per minute (aligned) and on display, DPI, theme or
//! clock changes. Closing it changes nothing on the desktop.
//!
//! Flags: `--data-dir <path>` (reads `config.toml` there; never writes it) and
//! `--exit-after-secs <n>` for tests and measurement.
//!
//! A GUI-subsystem program: it never opens a console window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod appbar;
#[cfg(windows)]
mod apps_index;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod backdrop;
#[cfg(windows)]
mod bar;
#[cfg(windows)]
mod bluetooth;
#[cfg(windows)]
mod clock;
#[cfg(windows)]
mod desktop_menu;
#[cfg(windows)]
mod diag;
#[cfg(windows)]
mod dock;
#[cfg(windows)]
mod frames;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod island;
#[cfg(windows)]
mod launcher;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod menu;
#[cfg(windows)]
mod module_host;
#[cfg(windows)]
mod notice;
#[cfg(windows)]
mod notify;
#[cfg(windows)]
mod overview;
#[cfg(windows)]
mod panel;
#[cfg(windows)]
mod policy;
#[cfg(windows)]
mod privacy;
#[cfg(windows)]
mod quick;
#[cfg(windows)]
mod radios;
#[cfg(windows)]
mod running;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod shader;
#[cfg(windows)]
mod status;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod today;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod wifi;
#[cfg(windows)]
mod windowing;
#[cfg(windows)]
mod workspaces;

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
    use crate::panel::{Panel, PanelDeps, PanelKind, WM_APP_CLOSE_PANEL, WM_APP_OPEN_PANEL};
    use crate::radios::Radios;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_WIN, RegisterHotKey,
    };

    /// Register a Win+Alt shortcut. If another app already owns it (Xbox Game
    /// Bar takes Win+Alt+R/T/M; some window managers take Win+Alt+arrows),
    /// fall back to Ctrl+Win+Alt with the same key, so the action still has
    /// a shortcut. The outcome goes to `logs\wimac-bar.log`.
    fn register_shortcut(id: i32, key: u32, what: &str) {
        // SAFETY: thread-level hotkeys (no window); released when the process exits.
        let primary = unsafe { RegisterHotKey(None, id, MOD_WIN | MOD_ALT | MOD_NOREPEAT, key) };
        if primary.is_ok() {
            return;
        }
        let alternate = what.replacen("Win+Alt+", "Ctrl+Win+Alt+", 1);
        // SAFETY: as above.
        match unsafe {
            RegisterHotKey(
                None,
                id,
                MOD_CONTROL | MOD_WIN | MOD_ALT | MOD_NOREPEAT,
                key,
            )
        } {
            Ok(()) => eprintln!("wimac-bar: {what} is used by another app; using {alternate}"),
            Err(e) => eprintln!("wimac-bar: shortcut {what} and {alternate} unavailable: {e}"),
        }
    }
    use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

    /// Hotkey ids.
    const HOTKEY_VOLUME: i32 = 1;
    const HOTKEY_CONTROL: i32 = 2;
    const HOTKEY_LAUNCHER: i32 = 3;
    const HOTKEY_MINIMISE: i32 = 30;
    const HOTKEY_RESTORE: i32 = 31;
    const HOTKEY_CYCLE: i32 = 32;
    const HOTKEY_SETTINGS: i32 = 33;
    const HOTKEY_DESK_PREV: i32 = 34;
    const HOTKEY_DESK_NEXT: i32 = 35;
    const HOTKEY_TODAY: i32 = crate::today::HOTKEY_ID;
    const HOTKEY_OVERVIEW: i32 = 37;
    /// Window-tool shortcuts (Win+Alt+key): id, virtual key, label, action.
    const WINDOW_KEYS: [(i32, u32, &str, Option<wimac_core::tiling::Tile>); 9] = {
        use wimac_core::tiling::Tile;
        [
            (20, 0x25, "Win+Alt+Left", Some(Tile::Left)),
            (21, 0x27, "Win+Alt+Right", Some(Tile::Right)),
            (22, 0x26, "Win+Alt+Up", Some(Tile::Fill)),
            (23, 0x28, "Win+Alt+Down", Some(Tile::Center)),
            (24, 0x31, "Win+Alt+1", Some(Tile::TopLeft)),
            (25, 0x32, "Win+Alt+2", Some(Tile::TopRight)),
            (26, 0x33, "Win+Alt+3", Some(Tile::BottomLeft)),
            (27, 0x34, "Win+Alt+4", Some(Tile::BottomRight)),
            // None = move to the next display.
            (28, 0x4E, "Win+Alt+N", None),
        ]
    };
    /// Thread message: build the dock (posted once, after the first frame).
    const WM_APP_BUILD_DOCK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 14;
    use crate::status::{StatusSources, WM_APP_STATUS};
    use crate::{clock, theme};
    use std::rc::Rc;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::System::Threading::GetCurrentThreadId;

    struct Args {
        data_dir: Option<PathBuf>,
        exit_after_secs: Option<u32>,
        /// Open a panel at startup (tests, screenshots): `volume`.
        open_panel: Option<String>,
        /// Open the startup panel in keyboard mode (tests, screenshots).
        focus: bool,
    }

    fn parse_args() -> Args {
        let v: Vec<String> = std::env::args().collect();
        let get = |flag: &str| v.iter().position(|a| a == flag).and_then(|i| v.get(i + 1));
        Args {
            data_dir: get("--data-dir").map(PathBuf::from),
            exit_after_secs: get("--exit-after-secs").and_then(|s| s.parse().ok()),
            open_panel: get("--open-panel").cloned(),
            focus: v.iter().any(|a| a == "--focus"),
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

    fn build(
        gfx: &Gfx,
        config: &Config,
        sources: &StatusSources,
        backdrop: Option<&crate::backdrop::Backdrop>,
    ) -> Result<Vec<Bar>> {
        let displays = Win32DisplayProvider.displays().map_err(to_error)?;
        let mode = theme::resolve(config.appearance.theme, theme::system_uses_light_theme());
        let palette = theme::palette(mode);
        let mut bars = Vec::with_capacity(displays.len());
        for d in &displays {
            bars.push(Bar::new(
                gfx,
                d,
                mode,
                palette,
                backdrop,
                config.general.workspaces,
                config.general.clock_opens,
            )?);
        }
        draw_all(gfx, &bars, sources)?;
        Ok(bars)
    }

    /// Create the dock on the primary display, if enabled and non-empty.
    fn build_dock(
        gfx: &Rc<Gfx>,
        icons: &crate::icons::Icons,
        backdrop: Option<&crate::backdrop::Backdrop>,
        config: &Config,
    ) -> Option<crate::dock::Dock> {
        if !config.dock.enabled {
            return None;
        }
        let pins = crate::dock::resolve_items(&config.dock.pinned, config.dock.customized);
        let pinned = pins.len();
        let items = crate::dock::merge(pins, &crate::running::running_apps());
        if items.is_empty() {
            return None;
        }
        let displays = Win32DisplayProvider.displays().ok()?;
        let mode = theme::resolve(config.appearance.theme, theme::system_uses_light_theme());
        let reduced_motion = !theme::animations_enabled(config.appearance.motion);
        let dock = crate::dock::Dock::new(
            gfx.clone(),
            icons,
            backdrop,
            displays.first()?,
            items,
            crate::dock::DockStyle {
                mode,
                pinned,
                reduced_motion,
                auto_hide: config.dock.auto_hide,
            },
        );
        match dock {
            Ok(d) => {
                d.set_overlapped(crate::running::any_window_overlaps(d.shown_rect()));
                Some(d)
            }
            Err(e) => {
                eprintln!("wimac-bar: dock failed: {e}");
                None
            }
        }
    }

    /// Change the pinned apps and save them to config.toml atomically.
    ///
    /// The file is re-read first so edits made elsewhere are kept; only the
    /// dock section changes. The first edit materialises the default pins so
    /// they do not silently disappear.
    fn edit_pins(
        paths: &Paths,
        config: &mut Config,
        edit: impl FnOnce(&mut Vec<String>),
    ) -> std::result::Result<(), String> {
        let mut pins: Vec<String> = if config.dock.customized {
            config.dock.pinned.clone()
        } else {
            crate::dock::resolve_items(&config.dock.pinned, false)
                .into_iter()
                .map(|i| i.path)
                .collect()
        };
        edit(&mut pins);
        let file = paths.config_file();
        let mut on_disk = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| wimac_config::parse(&t).ok())
            .unwrap_or_else(|| config.clone());
        on_disk.dock.pinned = pins.clone();
        on_disk.dock.customized = true;
        wimac_config::save(&file, &on_disk).map_err(|e| e.to_string())?;
        config.dock.pinned = pins;
        config.dock.customized = true;
        Ok(())
    }

    /// Open the launcher on the primary display.
    fn open_launcher(
        gfx: &Rc<Gfx>,
        icons: &Rc<crate::icons::Icons>,
        index: &crate::apps_index::AppIndex,
        backdrop: Option<&crate::backdrop::Backdrop>,
        config: &Config,
        ui_thread: u32,
    ) -> Option<crate::launcher::Launcher> {
        let displays = Win32DisplayProvider.displays().ok()?;
        let mode = theme::resolve(config.appearance.theme, theme::system_uses_light_theme());
        let deps = crate::launcher::LauncherDeps {
            gfx: gfx.clone(),
            icons: icons.clone(),
            index: index.clone(),
            owner_thread: ui_thread,
        };
        match crate::launcher::Launcher::open(deps, backdrop, displays.first()?, mode) {
            Ok(l) => {
                // Test hook for screenshots: type a query on open.
                if let Ok(q) = std::env::var("WIMAC_LAUNCHER_QUERY") {
                    l.type_text(&q);
                }
                Some(l)
            }
            Err(e) => {
                eprintln!("wimac-bar: launcher failed: {e}");
                None
            }
        }
    }

    /// Create the media island on the primary display.
    fn build_island(
        gfx: &Rc<Gfx>,
        icons: &Rc<crate::icons::Icons>,
        media: &Rc<crate::media::Media>,
        config: &Config,
    ) -> Option<crate::island::Island> {
        if !config.island.enabled {
            return None;
        }
        let displays = Win32DisplayProvider.displays().ok()?;
        let reduced = !theme::animations_enabled(config.appearance.motion);
        match crate::island::Island::new(
            gfx.clone(),
            icons.clone(),
            media.clone(),
            displays.first()?,
            reduced,
        ) {
            Ok(i) => {
                // Test hook for screenshots: a sample track when nothing reports one.
                let demo =
                    std::env::var_os("WIMAC_ISLAND_DEMO").map(|_| crate::media::NowPlaying {
                        title: "Afterglow".into(),
                        artist: "Demo Session".into(),
                        playing: true,
                        // Optional cover image for screenshots.
                        art: std::env::var("WIMAC_ISLAND_DEMO_ART")
                            .ok()
                            .and_then(|p| std::fs::read(p).ok()),
                        source: String::new(),
                        ..Default::default()
                    });
                i.set_media(demo.clone().or_else(|| media.now_playing()));
                if demo.is_some() && std::env::var_os("WIMAC_ISLAND_EXPANDED").is_some() {
                    i.set_expanded(true);
                }
                // Test hook for screenshots: a sample notification.
                if std::env::var_os("WIMAC_ISLAND_NOTIF").is_some() {
                    i.show_notification(crate::notify::Notif {
                        app: "Discord".into(),
                        aumid: String::new(),
                        title: "Alex".into(),
                        body: "Are you coming tonight?".into(),
                    });
                }
                Some(i)
            }
            Err(e) => {
                eprintln!("wimac-bar: island failed: {e}");
                None
            }
        }
    }

    /// Open WiMac Settings, or bring it to the front if it is already open.
    fn open_or_focus_settings(
        settings: &mut Option<crate::settings::Settings>,
        gfx: &Rc<Gfx>,
        backdrop: Option<&crate::backdrop::Backdrop>,
        config: &Config,
        paths: &Paths,
        ui_thread: u32,
    ) {
        if let Some(s) = settings {
            s.focus();
            return;
        }
        let Some(display) = Win32DisplayProvider
            .displays()
            .ok()
            .and_then(|d| d.into_iter().next())
        else {
            return;
        };
        let mode = theme::resolve(config.appearance.theme, theme::system_uses_light_theme());
        match crate::settings::Settings::open(
            gfx.clone(),
            backdrop,
            &display,
            mode,
            crate::panel::system_accent(),
            config.clone(),
            paths.config_file(),
            ui_thread,
        ) {
            Ok(s) => *settings = Some(s),
            Err(e) => crate::notice::report(format!("Couldn't open Settings: {e}")),
        }
    }

    /// Push privacy dots and the live activity to a (possibly rebuilt) island.
    fn island_extras(
        island: &Option<crate::island::Island>,
        config: &Config,
        in_use: &crate::privacy::InUse,
        demo: bool,
        live: Option<String>,
        focus: bool,
    ) {
        if let Some(i) = island {
            i.set_glass(config.island.glass);
            i.set_focus(focus);
            let on = config.island.privacy;
            i.set_privacy(
                demo || (on && !in_use.mic.is_empty()),
                demo || (on && !in_use.cam.is_empty()),
            );
            i.set_live(live);
        }
    }

    /// The notch's live text: a running quick timer, else a module's activity.
    fn live_text(
        timer_end: Option<Instant>,
        modules: &crate::module_host::ModuleHost,
    ) -> Option<String> {
        timer_end
            .map(|end| {
                let left = end.saturating_duration_since(Instant::now());
                crate::quick::countdown(left.as_millis().div_ceil(1000) as u64)
            })
            .or_else(|| modules.activity())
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
        // WIMAC_PROFILE=1 prints how long each startup phase takes.
        let profile = std::env::var_os("WIMAC_PROFILE").is_some();
        let mut last = Instant::now();
        let mut phase = |name: &str| {
            if profile {
                eprintln!(
                    "profile: {name:<14} {:6.1} ms",
                    last.elapsed().as_secs_f64() * 1000.0
                );
            }
            last = Instant::now();
        };
        let args = parse_args();
        // One bar per data directory: a second copy would stack another bar.
        let paths = args
            .data_dir
            .clone()
            .map(Paths::at)
            .map(Ok)
            .unwrap_or_else(Paths::user_default)
            .map_err(to_error)?;
        let Some(_instance) =
            wimac_platform::win::acquire_instance(&format!("{}.Bar", paths.instance_name()))
                .map_err(to_error)?
        else {
            eprintln!("wimac-bar: already running");
            return Ok(());
        };
        // Graceful quit requested by the core: a per-user named event, waited on
        // by a helper thread that posts WM_QUIT to this UI thread.
        let quit_event =
            wimac_platform::win::NamedEvent::create(&format!("{}.Bar.quit", paths.instance_name()))
                .map_err(to_error)?;
        // SAFETY: no preconditions.
        let main_thread = unsafe { GetCurrentThreadId() };
        let raw = quit_event.raw().0 as isize;
        std::thread::Builder::new()
            .name("wimac-bar-quit".into())
            .spawn(move || {
                // SAFETY: the event handle stays open for the life of the
                // process (`quit_event` lives until `run` returns, and the
                // process exits right after).
                unsafe {
                    let h = windows::Win32::Foundation::HANDLE(raw as *mut _);
                    if windows::Win32::System::Threading::WaitForSingleObject(
                        h,
                        windows::Win32::System::Threading::INFINITE,
                    ) == windows::Win32::Foundation::WAIT_OBJECT_0
                    {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                            main_thread,
                            windows::Win32::UI::WindowsAndMessaging::WM_QUIT,
                            windows::Win32::Foundation::WPARAM(0),
                            windows::Win32::Foundation::LPARAM(0),
                        );
                    }
                }
            })
            .map_err(to_error)?;
        // `wimac.exe --today` (desktop menu) signals this event: open Today.
        let today_event = wimac_platform::win::NamedEvent::create(&format!(
            "{}.Bar.today",
            paths.instance_name()
        ))
        .map_err(to_error)?;
        let today_raw = today_event.raw().0 as isize;
        std::thread::Builder::new()
            .name("wimac-bar-today".into())
            .spawn(move || {
                loop {
                    // SAFETY: the event handle stays open for the life of the
                    // process (`today_event` lives until `run` returns).
                    unsafe {
                        let h = windows::Win32::Foundation::HANDLE(today_raw as *mut _);
                        if windows::Win32::System::Threading::WaitForSingleObject(
                            h,
                            windows::Win32::System::Threading::INFINITE,
                        ) != windows::Win32::Foundation::WAIT_OBJECT_0
                        {
                            break;
                        }
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                            main_thread,
                            windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY,
                            windows::Win32::Foundation::WPARAM(crate::today::HOTKEY_ID as usize),
                            windows::Win32::Foundation::LPARAM(0),
                        );
                    }
                }
            })
            .map_err(to_error)?;
        let mut config = read_config(args.data_dir.clone());
        crate::desktop_menu::sync(config.general.desktop_menu);
        // Modules (ADR-016): only those listed with enabled = true.
        let instance = paths.instance_name();
        let mut modules =
            crate::module_host::ModuleHost::start(&config.module, &instance, main_thread);
        // Opt-in: keep the Windows taskbar hidden while the bar runs (ADR-015).
        let taskbar_state = paths
            .config_file()
            .parent()
            .map(wimac_platform::win::taskbar::state_file)
            .unwrap_or_default();
        let mut taskbar = config
            .general
            .hide_taskbar
            .then(|| wimac_platform::win::taskbar::TaskbarHider::new(taskbar_state.clone()));
        phase("instance+cfg");
        enable_per_monitor_dpi_awareness();
        // SAFETY: querying the current module handle has no preconditions.
        let hinst = unsafe { GetModuleHandleW(None)? };
        bar::register_class(hinst.into())?;
        crate::panel::register_class(hinst.into())?;
        crate::dock::register_class(hinst.into())?;
        crate::menu::register_class(hinst.into())?;
        crate::launcher::register_class(hinst.into())?;
        crate::overview::register_class(hinst.into())?;
        crate::notice::register_class(hinst.into())?;
        crate::island::register_class(hinst.into())?;
        crate::settings::register_class(hinst.into())?;
        // SAFETY: first COM use on this (UI) thread; STA for the audio callback
        // registration. Balanced implicitly at process exit.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        // SAFETY: no preconditions.
        let ui_thread = unsafe { GetCurrentThreadId() };
        phase("com");
        let sources = StatusSources::start(ui_thread);
        phase("status");
        let radios = Rc::new(Radios::start(ui_thread));
        phase("radios");
        let wifi = Rc::new(crate::wifi::Wifi::open(ui_thread));
        phase("wifi");
        let audio = Rc::new(crate::audio::Audio::new()?);
        phase("audio");
        let icons = Rc::new(crate::icons::Icons::new()?);
        // Installed apps for the launcher, indexed in the background.
        let app_index = crate::apps_index::AppIndex::start();
        let mut launcher: Option<crate::launcher::Launcher> = None;
        let mut overview: Option<crate::overview::Overview> = None;
        let mut notice: Option<crate::notice::Notice> = None;
        // Now-playing media for the island (worker thread, event-driven).
        let media = Rc::new(crate::media::Media::start(ui_thread));
        // New Windows notifications for the island. Only while shown: for an
        // unpackaged app this is a 3 s poll, which costs idle CPU.
        let wants_notifs = |c: &Config| c.island.enabled && c.island.notifications;
        let mut notifications =
            wants_notifs(&config).then(|| crate::notify::Notifications::start(ui_thread));
        phase("icons+index");
        let gfx = Rc::new(Gfx::new()?);
        // Frosted glass (None when Windows transparency effects are off).
        phase("gfx");
        crate::panel::set_accent(&config.appearance.accent);
        let mut backdrop = config
            .appearance
            .transparency
            .then(crate::backdrop::Backdrop::new)
            .flatten()
            .map(Rc::new);
        let mut settings: Option<crate::settings::Settings> = None;
        let mut panel: Option<Panel> = None;
        // When and which panel last closed, so a click on its own icon (which
        // first deactivates and closes it) toggles instead of reopening.
        let mut last_closed: Option<(PanelKind, Instant)> = None;
        phase("backdrop");
        // Virtual desktops: read once, then follow registry change events.
        crate::workspaces::refresh();
        let _desktops_watch = crate::workspaces::Watcher::start(ui_thread);
        let mut bars = build(&gfx, &config, &sources, backdrop.as_deref())?;
        phase("bars");
        let mut island = build_island(&gfx, &icons, &media, &config);
        // Island extras: mic/camera dots (event-driven) and volume/battery
        // cards, which appear only on real changes after start-up.
        let _privacy_watch = crate::privacy::Watcher::start(ui_thread);
        // Focus: WiMac's own switch, or Windows' Do Not Disturb (watched).
        let mut focus_on = false;
        let mut dnd = crate::privacy::windows_dnd();
        let _dnd_watch = crate::privacy::Watcher::start_for(
            crate::privacy::NOTIFICATION_SETTINGS,
            crate::privacy::WM_APP_DND,
            ui_thread,
        );
        // Quick timer: end time, 1 s thread timer while running, and its menu.
        let mut timer_end: Option<Instant> = None;
        let mut timer_tick: usize = 0;
        let mut quick_menu: Option<(crate::menu::Menu, Vec<crate::quick::QuickAction>)> = None;
        let mut in_use = crate::privacy::read();
        let mut last_status = sources.read();
        let demo_privacy = std::env::var_os("WIMAC_PRIVACY_DEMO").is_some();
        island_extras(
            &island,
            &config,
            &in_use,
            demo_privacy,
            live_text(timer_end, &modules),
            focus_on || dnd,
        );
        if std::env::var_os("WIMAC_ISLAND_HUD").is_some()
            && let Some(i) = &island
        {
            // Test hook for screenshots and smoke tests.
            i.show_hud(crate::island::volume_hud(0.62, false));
        }
        // The dock is built right after the bar's first frame (WM_APP_BUILD_DOCK)
        // so loading its icons does not delay the bar.
        let mut dock: Option<crate::dock::Dock> = None;
        // SAFETY: plain message to our own thread.
        let _ = unsafe {
            windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                ui_thread,
                WM_APP_BUILD_DOCK,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            )
        };
        // Running-app indicators: window events are debounced by a short timer.
        let _window_watch = crate::running::WindowWatch::start(ui_thread);
        let mut windows_timer = 0usize;
        let mut dock_key = dock.as_ref().map(|d| d.key()).unwrap_or_default();
        // Open dock menu, with the item and actions it was opened for.
        let mut dock_menu: Option<(
            crate::menu::Menu,
            crate::dock::DockItem,
            Vec<crate::dock::DockAction>,
        )> = None;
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

        let startup_panel = match args.open_panel.as_deref() {
            Some("volume" | "output") => Some(PanelKind::Volume),
            Some("control") => Some(PanelKind::Control),
            Some("today") => Some(PanelKind::Today),
            Some("wifi" | "bluetooth") => Some(PanelKind::Control),
            _ => None,
        };
        if let Some(kind) = startup_panel
            && let Ok(ds) = Win32DisplayProvider.displays()
        {
            let d = &ds[0];
            let ax = (d.bounds.right - d.to_physical(180.0)) as u16 as isize;
            let ay = (d.bounds.top + d.to_physical(bar::BAR_HEIGHT_DIP)) as u16 as isize;
            // SAFETY: posting to our own thread.
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    ui_thread,
                    WM_APP_OPEN_PANEL,
                    windows::Win32::Foundation::WPARAM(kind as usize),
                    windows::Win32::Foundation::LPARAM(ax | (ay << 16)),
                )
            };
        }

        // Global shortcuts: Win+Alt+V (Volume), Win+Alt+C (Control Center).
        // A combination another app already owns is skipped, not fatal.
        for (id, key, what) in [
            (HOTKEY_VOLUME, 0x56u32, "Win+Alt+V"),
            (HOTKEY_CONTROL, 0x43, "Win+Alt+C"),
            (HOTKEY_LAUNCHER, 0x20, "Win+Alt+Space"),
        ] {
            register_shortcut(id, key, what);
        }
        for (id, key, what, _) in WINDOW_KEYS {
            register_shortcut(id, key, what);
        }
        // Focus shortcuts: minimise, restore last minimised, cycle app windows.
        for (id, key, what) in [
            (HOTKEY_MINIMISE, 0x4D, "Win+Alt+M"),
            (HOTKEY_RESTORE, 0x52, "Win+Alt+R"),
            (HOTKEY_CYCLE, 0xC0, "Win+Alt+`"),
            (HOTKEY_SETTINGS, 0xBC, "Win+Alt+,"),
            (HOTKEY_DESK_PREV, 0x21, "Win+Alt+PageUp"),
            (HOTKEY_DESK_NEXT, 0x22, "Win+Alt+PageDown"),
            (HOTKEY_TODAY, 0x54, "Win+Alt+T"),
            (HOTKEY_OVERVIEW, 0x09, "Win+Alt+Tab"),
        ] {
            register_shortcut(id, key, what);
        }
        let mut keyboard_open = args.focus;
        if std::env::var_os("WIMAC_OPEN_SETTINGS").is_some() {
            // Test hook for screenshots: open Settings at startup.
            open_or_focus_settings(
                &mut settings,
                &gfx,
                backdrop.as_deref(),
                &config,
                &paths,
                ui_thread,
            );
        }
        if let Ok(path) = std::env::var("WIMAC_TEST_LAUNCH") {
            // Test hook for screenshots: launch a (missing) path at startup.
            crate::dock::launch_path("Test app", &path);
        }
        if std::env::var("WIMAC_LAUNCHER_QUERY").is_ok() {
            // Give the background index a moment, then open (screenshots).
            std::thread::sleep(std::time::Duration::from_millis(1500));
            launcher = open_launcher(
                &gfx,
                &icons,
                &app_index,
                backdrop.as_deref(),
                &config,
                ui_thread,
            );
        }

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
                        // Volume or battery changed: a quick card in the island.
                        let now = sources.read();
                        if config.island.status
                            && let Some(i) = &island
                        {
                            if now.volume != last_status.volume
                                && let Some((level, muted)) = now.volume
                                && last_status.volume.is_some()
                            {
                                i.show_hud(crate::island::volume_hud(level, muted));
                            }
                            if let Some(h) =
                                crate::island::battery_hud(last_status.battery, now.battery)
                            {
                                i.show_hud(h);
                            }
                        }
                        last_status = now;
                        // Network changes may change the network name; the radio
                        // worker only posts back if something actually changed.
                        radios.refresh();
                        if let Some(p) = &panel {
                            p.refresh();
                        }
                        continue;
                    }
                    WM_HOTKEY if WINDOW_KEYS.iter().any(|k| k.0 == msg.wParam.0 as i32) => {
                        let action = WINDOW_KEYS
                            .iter()
                            .find(|k| k.0 == msg.wParam.0 as i32)
                            .and_then(|k| k.3);
                        let result = match action {
                            Some(tile) => crate::windowing::snap(tile),
                            None => crate::windowing::to_next_display(),
                        };
                        if let Err(text) = result {
                            crate::notice::report(text);
                        }
                        continue;
                    }
                    WM_HOTKEY
                        if [HOTKEY_MINIMISE, HOTKEY_RESTORE, HOTKEY_CYCLE]
                            .contains(&(msg.wParam.0 as i32)) =>
                    {
                        let result = match msg.wParam.0 as i32 {
                            HOTKEY_MINIMISE => crate::windowing::minimise(),
                            HOTKEY_RESTORE => crate::windowing::restore_last(),
                            _ => crate::windowing::cycle_app_windows(),
                        };
                        if let Err(text) = result {
                            crate::notice::report(text);
                        }
                        continue;
                    }
                    crate::settings::WM_APP_OPEN_SETTINGS => {
                        open_or_focus_settings(
                            &mut settings,
                            &gfx,
                            backdrop.as_deref(),
                            &config,
                            &paths,
                            ui_thread,
                        );
                        continue;
                    }
                    crate::privacy::WM_APP_DND => {
                        dnd = crate::privacy::windows_dnd();
                        island_extras(
                            &island,
                            &config,
                            &in_use,
                            demo_privacy,
                            live_text(timer_end, &modules),
                            focus_on || dnd,
                        );
                        continue;
                    }
                    crate::island::WM_APP_ISLAND_MENU => {
                        quick_menu = None;
                        let Some(display) = Win32DisplayProvider
                            .displays()
                            .ok()
                            .and_then(|ds| ds.into_iter().next())
                        else {
                            continue;
                        };
                        let rows = crate::quick::menu(timer_end.is_some(), focus_on);
                        let spec = crate::menu::MenuSpec {
                            items: rows.iter().map(|r| r.0.clone()).collect(),
                            tag: crate::quick::MENU_TAG,
                            anchor: (
                                (msg.lParam.0 & 0xFFFF) as i16 as i32,
                                ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as i32,
                            ),
                            monitor: (display.bounds.left, display.bounds.right),
                            dpi: display.dpi,
                            mode: theme::resolve(
                                config.appearance.theme,
                                theme::system_uses_light_theme(),
                            ),
                            owner_thread: ui_thread,
                            drop_down: true,
                        };
                        match crate::menu::Menu::open(gfx.clone(), backdrop.as_deref(), spec) {
                            Ok(m) => {
                                quick_menu = Some((m, rows.into_iter().map(|r| r.1).collect()))
                            }
                            Err(e) => eprintln!("wimac-bar: quick menu failed: {e}"),
                        }
                        continue;
                    }
                    WM_TIMER if timer_tick != 0 && msg.wParam.0 == timer_tick => {
                        if timer_end.is_some_and(|end| Instant::now() >= end) {
                            timer_end = None;
                            // SAFETY: killing our own thread timer.
                            let _ = unsafe { KillTimer(None, timer_tick) };
                            timer_tick = 0;
                            if let Some(i) = &island {
                                i.show_hud(crate::island::Hud {
                                    glyph: '\u{E916}',
                                    label: "Timer done".into(),
                                    level: None,
                                    tint: 0x8CC0EA,
                                });
                            }
                            // SAFETY: plays the default system sound.
                            let _ = unsafe {
                                windows::Win32::System::Diagnostics::Debug::MessageBeep(
                                    windows::Win32::UI::WindowsAndMessaging::MB_OK,
                                )
                            };
                        }
                        island_extras(
                            &island,
                            &config,
                            &in_use,
                            demo_privacy,
                            live_text(timer_end, &modules),
                            focus_on || dnd,
                        );
                        continue;
                    }
                    crate::privacy::WM_APP_PRIVACY => {
                        in_use = crate::privacy::read();
                        island_extras(
                            &island,
                            &config,
                            &in_use,
                            demo_privacy,
                            live_text(timer_end, &modules),
                            focus_on || dnd,
                        );
                        continue;
                    }
                    crate::module_host::WM_APP_MODULE => {
                        island_extras(
                            &island,
                            &config,
                            &in_use,
                            demo_privacy,
                            live_text(timer_end, &modules),
                            focus_on || dnd,
                        );
                        crate::module_host::set_items(modules.items());
                        for text in modules.take_notices() {
                            crate::notice::report(text);
                        }
                        draw_all(&gfx, &bars, &sources)?;
                        continue;
                    }
                    crate::module_host::WM_APP_MODULE_CLICK => {
                        modules.click(msg.wParam.0);
                        continue;
                    }
                    crate::workspaces::WM_APP_DESKTOPS => {
                        crate::workspaces::refresh();
                        draw_all(&gfx, &bars, &sources)?;
                        continue;
                    }
                    crate::workspaces::WM_APP_DESKTOP_GO => {
                        if let Err(text) = crate::workspaces::go(msg.wParam.0) {
                            crate::notice::report(text);
                        }
                        continue;
                    }
                    WM_HOTKEY
                        if [HOTKEY_DESK_PREV, HOTKEY_DESK_NEXT]
                            .contains(&(msg.wParam.0 as i32)) =>
                    {
                        let delta = if msg.wParam.0 as i32 == HOTKEY_DESK_PREV {
                            -1
                        } else {
                            1
                        };
                        if let Err(text) = crate::workspaces::step(delta) {
                            crate::notice::report(text);
                        }
                        continue;
                    }
                    WM_HOTKEY if msg.wParam.0 as i32 == HOTKEY_SETTINGS => {
                        open_or_focus_settings(
                            &mut settings,
                            &gfx,
                            backdrop.as_deref(),
                            &config,
                            &paths,
                            ui_thread,
                        );
                        continue;
                    }
                    crate::settings::WM_APP_SETTINGS_CLOSE => {
                        settings = None;
                        continue;
                    }
                    crate::settings::WM_APP_CONFIG => {
                        // Settings changed: reload and rebuild every surface.
                        let old_modules = config.module.clone();
                        config = read_config(args.data_dir.clone());
                        crate::desktop_menu::sync(config.general.desktop_menu);
                        if config.module != old_modules {
                            // Stop the old set before starting the new one.
                            drop(std::mem::replace(
                                &mut modules,
                                crate::module_host::ModuleHost::start(&[], &instance, main_thread),
                            ));
                            modules = crate::module_host::ModuleHost::start(
                                &config.module,
                                &instance,
                                main_thread,
                            );
                        }
                        if config.general.hide_taskbar != taskbar.is_some() {
                            // Dropping the hider shows the taskbar again.
                            taskbar = config.general.hide_taskbar.then(|| {
                                wimac_platform::win::taskbar::TaskbarHider::new(
                                    taskbar_state.clone(),
                                )
                            });
                        }
                        if wants_notifs(&config) != notifications.is_some() {
                            notifications = wants_notifs(&config)
                                .then(|| crate::notify::Notifications::start(ui_thread));
                        }
                        crate::panel::set_accent(&config.appearance.accent);
                        panel = None;
                        launcher = None;
                        dock_menu = None;
                        bars.clear();
                        drop(dock.take());
                        drop(island.take());
                        backdrop = config
                            .appearance
                            .transparency
                            .then(crate::backdrop::Backdrop::new)
                            .flatten()
                            .map(Rc::new);
                        bars = build(&gfx, &config, &sources, backdrop.as_deref())?;
                        dock = build_dock(&gfx, &icons, backdrop.as_deref(), &config);
                        dock_key = dock.as_ref().map(|d| d.key()).unwrap_or_default();
                        island = build_island(&gfx, &icons, &media, &config);
                        island_extras(
                            &island,
                            &config,
                            &in_use,
                            demo_privacy,
                            live_text(timer_end, &modules),
                            focus_on || dnd,
                        );
                        continue;
                    }
                    WM_HOTKEY if msg.wParam.0 as i32 == HOTKEY_LAUNCHER => {
                        // Toggle: a second press closes it.
                        if launcher.take().is_none() {
                            launcher = open_launcher(
                                &gfx,
                                &icons,
                                &app_index,
                                backdrop.as_deref(),
                                &config,
                                ui_thread,
                            );
                        }
                        continue;
                    }
                    crate::notice::WM_APP_NOTICE => {
                        // Newest notice replaces any visible one.
                        while let Some(text) = crate::notice::next() {
                            notice = None;
                            let Some(display) = Win32DisplayProvider
                                .displays()
                                .ok()
                                .and_then(|ds| ds.into_iter().next())
                            else {
                                continue;
                            };
                            let mode = theme::resolve(
                                config.appearance.theme,
                                theme::system_uses_light_theme(),
                            );
                            match crate::notice::Notice::show(
                                gfx.clone(),
                                backdrop.as_deref(),
                                &display,
                                mode,
                                text,
                            ) {
                                Ok(n) => notice = Some(n),
                                Err(e) => eprintln!("wimac-bar: notice failed: {e}"),
                            }
                        }
                        continue;
                    }
                    crate::notice::WM_APP_NOTICE_CLOSE => {
                        if notice.as_ref().is_some_and(|n| n.is(msg.wParam.0)) {
                            notice = None;
                        }
                        continue;
                    }
                    WM_HOTKEY if msg.wParam.0 as i32 == HOTKEY_OVERVIEW => {
                        if overview.take().is_none()
                            && let Some(display) = Win32DisplayProvider
                                .displays()
                                .ok()
                                .and_then(|d| d.into_iter().next())
                        {
                            let mode = theme::resolve(
                                config.appearance.theme,
                                theme::system_uses_light_theme(),
                            );
                            overview = match crate::overview::Overview::open(
                                gfx.clone(),
                                icons.clone(),
                                backdrop.as_deref(),
                                &display,
                                mode,
                                ui_thread,
                            ) {
                                Some(Ok(o)) => Some(o),
                                Some(Err(e)) => {
                                    eprintln!("wimac-bar: overview failed: {e}");
                                    None
                                }
                                // Windows hasn't recorded any desktops yet.
                                None => None,
                            };
                        }
                        continue;
                    }
                    crate::overview::WM_APP_OVERVIEW_CLOSE => {
                        overview = None;
                        continue;
                    }
                    crate::launcher::WM_APP_LAUNCHER_CLOSE => {
                        launcher = None;
                        continue;
                    }
                    WM_HOTKEY => {
                        let kind = match msg.wParam.0 as i32 {
                            HOTKEY_VOLUME => PanelKind::Volume,
                            HOTKEY_TODAY => PanelKind::Today,
                            _ => PanelKind::Control,
                        };
                        if let Ok(ds) = Win32DisplayProvider.displays() {
                            let d = &ds[0];
                            let ax = (d.bounds.right - d.to_physical(160.0)) as u16 as isize;
                            let ay =
                                (d.bounds.top + d.to_physical(bar::BAR_HEIGHT_DIP)) as u16 as isize;
                            keyboard_open = true;
                            // SAFETY: posting to our own thread.
                            let _ = unsafe {
                                windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                                    ui_thread,
                                    WM_APP_OPEN_PANEL,
                                    windows::Win32::Foundation::WPARAM(kind as usize),
                                    windows::Win32::Foundation::LPARAM(ax | (ay << 16)),
                                )
                            };
                        }
                        continue;
                    }
                    WM_APP_OPEN_PANEL => {
                        let Some(kind) = PanelKind::from_wparam(msg.wParam.0) else {
                            continue;
                        };
                        let toggled_off = last_closed.is_some_and(|(k, t)| {
                            k == kind && t.elapsed() < std::time::Duration::from_millis(300)
                        });
                        if panel.as_ref().is_some_and(|p| p.kind == kind) || toggled_off {
                            panel = None;
                            last_closed = None;
                            continue;
                        }
                        let ax = (msg.lParam.0 & 0xFFFF) as i16 as i32;
                        let ay = ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as i32;
                        let displays = Win32DisplayProvider.displays().map_err(to_error)?;
                        let Some(d) = displays
                            .iter()
                            .find(|d| ax >= d.bounds.left && ax < d.bounds.right)
                        else {
                            continue;
                        };
                        let mode = theme::resolve(
                            config.appearance.theme,
                            theme::system_uses_light_theme(),
                        );
                        panel = None;
                        match Panel::open(
                            PanelDeps {
                                gfx: gfx.clone(),
                                endpoint: sources.endpoint(),
                                radios: radios.clone(),
                                wifi: wifi.clone(),
                                audio: audio.clone(),
                                icons: icons.clone(),
                                backdrop: backdrop.clone(),
                                owner_thread: ui_thread,
                            },
                            kind,
                            (ax, ay),
                            (d.bounds.left, d.bounds.right),
                            d.dpi,
                            mode,
                        ) {
                            Ok(p) => {
                                if std::mem::take(&mut keyboard_open) {
                                    p.focus_first();
                                }
                                match args.open_panel.as_deref() {
                                    Some("wifi") => p.show_wifi(),
                                    Some("bluetooth") => p.show_bluetooth(),
                                    Some("output") => p.show_output_devices(),
                                    _ => {}
                                }
                                panel = Some(p);
                            }
                            Err(e) => eprintln!("wimac-bar: panel failed: {e}"),
                        }
                        continue;
                    }
                    WM_APP_CLOSE_PANEL => {
                        if let Some(p) = panel.take() {
                            last_closed = Some((p.kind, Instant::now()));
                        }
                        continue;
                    }
                    crate::running::WM_APP_WINDOWS => {
                        if windows_timer == 0 {
                            // SAFETY: thread timer without callback.
                            windows_timer = unsafe { SetTimer(None, 0, 250, None) };
                        }
                        continue;
                    }
                    WM_TIMER if windows_timer != 0 && msg.wParam.0 == windows_timer => {
                        // SAFETY: killing our own thread timer.
                        let _ = unsafe { KillTimer(None, windows_timer) };
                        windows_timer = 0;
                        if config.dock.enabled {
                            let items = crate::dock::merge(
                                crate::dock::resolve_items(
                                    &config.dock.pinned,
                                    config.dock.customized,
                                ),
                                &crate::running::running_apps(),
                            );
                            let key = crate::dock::layout_key(&items);
                            if key != dock_key {
                                drop(dock.take());
                                dock = build_dock(&gfx, &icons, backdrop.as_deref(), &config);
                                dock_key = dock.as_ref().map(|d| d.key()).unwrap_or_default();
                            } else if let Some(d) = &dock {
                                // Same layout: refresh window handles for clicks.
                                d.set_items_windows(&items);
                            }
                            if let Some(d) = &dock {
                                d.set_overlapped(crate::running::any_window_overlaps(
                                    d.shown_rect(),
                                ));
                            }
                        }
                        continue;
                    }
                    WM_APP_BUILD_DOCK => {
                        let t = Instant::now();
                        dock = build_dock(&gfx, &icons, backdrop.as_deref(), &config);
                        dock_key = dock.as_ref().map(|d| d.key()).unwrap_or_default();
                        if profile {
                            eprintln!(
                                "profile: dock (deferred) {:6.1} ms",
                                t.elapsed().as_secs_f64() * 1000.0
                            );
                            // Same work as a rebuild after an app opens/closes.
                            let t = Instant::now();
                            drop(dock.take());
                            dock = build_dock(&gfx, &icons, backdrop.as_deref(), &config);
                            eprintln!(
                                "profile: dock rebuild    {:6.1} ms",
                                t.elapsed().as_secs_f64() * 1000.0
                            );
                        }
                        continue;
                    }
                    crate::dock::WM_APP_DOCK_MENU => {
                        dock_menu = None;
                        let Some((item, pinned)) = dock.as_ref().and_then(|d| d.item(msg.wParam.0))
                        else {
                            continue;
                        };
                        let actions = crate::dock::menu_actions(pinned, item.window.is_some());
                        let Some(display) = Win32DisplayProvider
                            .displays()
                            .ok()
                            .and_then(|ds| ds.into_iter().next())
                        else {
                            continue;
                        };
                        let spec = crate::menu::MenuSpec {
                            items: actions.iter().map(|a| a.label().to_string()).collect(),
                            tag: msg.wParam.0,
                            anchor: (
                                (msg.lParam.0 & 0xFFFF) as i16 as i32,
                                ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as i32,
                            ),
                            monitor: (display.bounds.left, display.bounds.right),
                            dpi: display.dpi,
                            mode: theme::resolve(
                                config.appearance.theme,
                                theme::system_uses_light_theme(),
                            ),
                            owner_thread: ui_thread,
                            drop_down: false,
                        };
                        match crate::menu::Menu::open(gfx.clone(), backdrop.as_deref(), spec) {
                            Ok(m) => dock_menu = Some((m, item, actions)),
                            Err(e) => eprintln!("wimac-bar: dock menu failed: {e}"),
                        }
                        continue;
                    }
                    crate::menu::WM_APP_MENU_PICK if msg.wParam.0 == crate::quick::MENU_TAG => {
                        let Some((_menu, actions)) = quick_menu.take() else {
                            continue;
                        };
                        let Some(action) = usize::try_from(msg.lParam.0)
                            .ok()
                            .and_then(|i| actions.get(i).copied())
                        else {
                            continue;
                        };
                        use crate::quick::QuickAction;
                        match action {
                            QuickAction::Timer(min) => {
                                timer_end = Some(
                                    Instant::now()
                                        + std::time::Duration::from_secs(u64::from(min) * 60),
                                );
                                if timer_tick == 0 {
                                    // SAFETY: thread timer without callback; killed when done.
                                    timer_tick = unsafe { SetTimer(None, 0, 1000, None) };
                                }
                            }
                            QuickAction::CancelTimer => {
                                timer_end = None;
                                // SAFETY: killing our own thread timer.
                                let _ = unsafe { KillTimer(None, timer_tick) };
                                timer_tick = 0;
                            }
                            QuickAction::FocusOn => focus_on = true,
                            QuickAction::FocusOff => focus_on = false,
                        }
                        island_extras(
                            &island,
                            &config,
                            &in_use,
                            demo_privacy,
                            live_text(timer_end, &modules),
                            focus_on || dnd,
                        );
                        continue;
                    }
                    crate::menu::WM_APP_MENU_PICK => {
                        let Some((_menu, item, actions)) = dock_menu.take() else {
                            continue;
                        };
                        let Some(action) = usize::try_from(msg.lParam.0)
                            .ok()
                            .and_then(|i| actions.get(i).copied())
                        else {
                            continue;
                        };
                        use crate::dock::DockAction;
                        let key = crate::running::path_key(&item.path);
                        let pins_changed = match action {
                            DockAction::Open | DockAction::NewWindow => {
                                crate::dock::launch_path(&item.name, &item.path);
                                false
                            }
                            DockAction::Quit => {
                                crate::running::close_app(&item.path);
                                false
                            }
                            DockAction::Pin => {
                                edit_pins(&paths, &mut config, |p| p.push(item.path.clone()))
                                    .map_err(|e| eprintln!("wimac-bar: could not save pins: {e}"))
                                    .is_ok()
                            }
                            DockAction::Unpin => edit_pins(&paths, &mut config, |p| {
                                p.retain(|x| crate::running::path_key(x) != key)
                            })
                            .map_err(|e| eprintln!("wimac-bar: could not save pins: {e}"))
                            .is_ok(),
                        };
                        if pins_changed {
                            drop(dock.take());
                            dock = build_dock(&gfx, &icons, backdrop.as_deref(), &config);
                            dock_key = dock.as_ref().map(|d| d.key()).unwrap_or_default();
                        }
                        continue;
                    }
                    crate::notify::WM_APP_TOAST => {
                        if let Some(n) = &notifications {
                            n.poke();
                        }
                        continue;
                    }
                    crate::notify::WM_APP_NOTIF => {
                        while let Some(n) = notifications.as_ref().and_then(|n| n.next()) {
                            // Focus holds them: Windows keeps them in its centre.
                            if focus_on || dnd {
                                continue;
                            }
                            if let Some(i) = &island {
                                i.show_notification(n);
                            }
                        }
                        continue;
                    }
                    crate::media::WM_APP_MEDIA => {
                        if let Some(i) = &island {
                            i.set_media(media.now_playing());
                            // Test hook for screenshots: show the card expanded.
                            if std::env::var_os("WIMAC_ISLAND_EXPANDED").is_some() {
                                i.set_expanded(true);
                            }
                        }
                        continue;
                    }
                    crate::dock::WM_APP_FULLSCREEN => {
                        if let Some(i) = &island {
                            i.set_visible(msg.lParam.0 == 0);
                        }
                        if let Some(d) = &dock {
                            d.set_visible(msg.lParam.0 == 0);
                        }
                        continue;
                    }
                    WM_APP_REBUILD => {
                        panel = None;
                        bars.clear();
                        bars = build(&gfx, &config, &sources, backdrop.as_deref())?;
                        drop(dock.take());
                        dock = build_dock(&gfx, &icons, backdrop.as_deref(), &config);
                        dock_key = dock.as_ref().map(|d| d.key()).unwrap_or_default();
                        drop(island.take());
                        island = build_island(&gfx, &icons, &media, &config);
                        island_extras(
                            &island,
                            &config,
                            &in_use,
                            demo_privacy,
                            live_text(timer_end, &modules),
                            focus_on || dnd,
                        );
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
