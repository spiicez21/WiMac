//! WiMac Settings: a Windows 11 style window drawn with WiMac's own Fluent
//! toolkit (ADR-013), living in the bar's UI process so changes apply at
//! once. Open it with Win+Alt+, or by clicking "WiMac" in the bar.
//!
//! The row model ([`sections`], [`apply`]) is pure and tested; the window
//! only draws it, routes input, saves `config.toml` atomically and asks the
//! main loop to reload ([`WM_APP_CONFIG`]).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use wimac_config::{AutoHide, Config, Motion, Theme};
use wimac_platform::DisplayInfo;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionTarget};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UIA_AutomationFocusChangedEventId, UiaRaiseAutomationEvent,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HTCAPTION,
    HTCLIENT, IDC_ARROW, LoadCursorW, PostThreadMessageW, RegisterClassExW, SW_SHOW,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, WM_APP, WM_CLOSE, WM_GETOBJECT, WM_KEYDOWN,
    WM_LBUTTONUP, WM_NCHITTEST, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::backdrop::Backdrop;
use crate::gfx::Gfx;
use crate::theme::Mode;
use crate::uia::BarProvider;

/// Thread message: config.toml changed; reload and rebuild the UI.
pub const WM_APP_CONFIG: u32 = WM_APP + 17;
/// Thread message: the settings window wants to close.
pub const WM_APP_SETTINGS_CLOSE: u32 = WM_APP + 18;
/// Thread message: open the settings window.
pub const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 19;
const CLASS_NAME: PCWSTR = w!("WiMacSettings");

const WIDTH: f32 = 600.0;
const HEADER_H: f32 = 52.0;
const SECTION_H: f32 = 30.0;
const ROW_H: f32 = 42.0;
const PAD: f32 = 20.0;
const GLYPH_CLOSE: char = '\u{E8BB}';

/// Named accent colours offered in Settings (Windows' own palette tones).
pub const ACCENTS: [(&str, &str); 6] = [
    ("System", "system"),
    ("Blue", "#0078D4"),
    ("Purple", "#8764B8"),
    ("Pink", "#E3008C"),
    ("Green", "#107C10"),
    ("Orange", "#CA5010"),
];

/// Which setting a row controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// appearance.theme
    Theme,
    /// appearance.accent
    Accent,
    /// appearance.transparency
    Transparency,
    /// appearance.motion
    Motion,
    /// dock.enabled
    DockEnabled,
    /// dock.auto_hide
    DockAutoHide,
    /// general.hide_taskbar
    HideTaskbar,
    /// general.workspaces
    Workspaces,
    /// general.clock_opens
    ClockOpens,
    /// Open the Today panel.
    OpenToday,
    /// general.desktop_menu
    DesktopMenu,
    /// island.enabled
    Island,
    /// island.notifications
    Notifications,
    /// Open config.toml in Notepad.
    OpenConfig,
    /// Write a diagnostics folder to the Desktop.
    ExportDiagnostics,
    /// Quit WiMac cleanly (core and bar).
    Quit,
}

/// A row's control and current value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Segmented choice: labels and the selected index.
    Choice(Vec<&'static str>, usize),
    /// On/off switch.
    Toggle(bool),
    /// A button with a label.
    Button(&'static str),
}

/// One settings row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// What it controls.
    pub key: Key,
    /// Label on the left.
    pub label: &'static str,
    /// Control on the right.
    pub control: Control,
}

/// Pure: the settings page for `c`, as titled sections of rows.
pub fn sections(c: &Config) -> Vec<(&'static str, Vec<Row>)> {
    let accent = ACCENTS
        .iter()
        .position(|(_, v)| v.eq_ignore_ascii_case(&c.appearance.accent))
        .unwrap_or(0);
    let row = |key, label, control| Row {
        key,
        label,
        control,
    };
    vec![
        (
            "Appearance",
            vec![
                row(
                    Key::Theme,
                    "Theme",
                    Control::Choice(
                        vec!["System", "Light", "Dark"],
                        match c.appearance.theme {
                            Theme::System => 0,
                            Theme::Light => 1,
                            Theme::Dark => 2,
                        },
                    ),
                ),
                row(
                    Key::Accent,
                    "Accent colour",
                    Control::Choice(ACCENTS.iter().map(|a| a.0).collect(), accent),
                ),
                row(
                    Key::Transparency,
                    "Transparency effects",
                    Control::Toggle(c.appearance.transparency),
                ),
                row(
                    Key::Motion,
                    "Animations",
                    Control::Choice(
                        vec!["System", "Reduced", "Full"],
                        match c.appearance.motion {
                            Motion::System => 0,
                            Motion::Reduced => 1,
                            Motion::Full => 2,
                        },
                    ),
                ),
            ],
        ),
        (
            "Dock",
            vec![
                row(
                    Key::DockEnabled,
                    "Show the dock",
                    Control::Toggle(c.dock.enabled),
                ),
                row(
                    Key::DockAutoHide,
                    "Auto-hide",
                    Control::Choice(
                        vec!["Smart", "Always", "Never"],
                        match c.dock.auto_hide {
                            AutoHide::Smart => 0,
                            AutoHide::Always => 1,
                            AutoHide::Never => 2,
                        },
                    ),
                ),
                row(
                    Key::HideTaskbar,
                    "Hide the Windows taskbar",
                    Control::Toggle(c.general.hide_taskbar),
                ),
            ],
        ),
        (
            "Bar and widgets",
            vec![
                row(
                    Key::Workspaces,
                    "Show desktops in the bar",
                    Control::Choice(
                        vec!["Auto", "Always", "Never"],
                        match c.general.workspaces {
                            wimac_config::Workspaces::Auto => 0,
                            wimac_config::Workspaces::Always => 1,
                            wimac_config::Workspaces::Never => 2,
                        },
                    ),
                ),
                row(
                    Key::ClockOpens,
                    "Clicking the clock opens",
                    Control::Choice(
                        vec!["Notifications", "Today"],
                        match c.general.clock_opens {
                            wimac_config::ClockOpens::Notifications => 0,
                            wimac_config::ClockOpens::Today => 1,
                        },
                    ),
                ),
                row(
                    Key::OpenToday,
                    "Widgets: calendar and system (Win+Alt+T)",
                    Control::Button("Open"),
                ),
                row(
                    Key::DesktopMenu,
                    "Widgets in the desktop right-click menu",
                    Control::Toggle(c.general.desktop_menu),
                ),
            ],
        ),
        (
            "Island",
            vec![
                row(
                    Key::Island,
                    "Show the media island",
                    Control::Toggle(c.island.enabled),
                ),
                row(
                    Key::Notifications,
                    "Show notifications in the island",
                    Control::Toggle(c.island.notifications),
                ),
            ],
        ),
        (
            "About",
            vec![
                row(
                    Key::OpenConfig,
                    "Configuration file",
                    Control::Button("Open"),
                ),
                row(
                    Key::ExportDiagnostics,
                    "Diagnostics for a bug report",
                    Control::Button("Export"),
                ),
                row(
                    Key::Quit,
                    "Quit WiMac (the Windows desktop stays as it is)",
                    Control::Button("Quit"),
                ),
            ],
        ),
    ]
}

/// Pure: apply choosing option `index` (or toggling, for switches) to `c`.
/// Returns false for keys that are actions, not settings.
pub fn apply(c: &mut Config, key: Key, index: usize) -> bool {
    match key {
        Key::Theme => c.appearance.theme = [Theme::System, Theme::Light, Theme::Dark][index.min(2)],
        Key::Accent => c.appearance.accent = ACCENTS[index.min(ACCENTS.len() - 1)].1.to_string(),
        Key::Transparency => c.appearance.transparency = !c.appearance.transparency,
        Key::Motion => {
            c.appearance.motion = [Motion::System, Motion::Reduced, Motion::Full][index.min(2)]
        }
        Key::DockEnabled => c.dock.enabled = !c.dock.enabled,
        Key::DockAutoHide => {
            c.dock.auto_hide = [AutoHide::Smart, AutoHide::Always, AutoHide::Never][index.min(2)]
        }
        Key::HideTaskbar => c.general.hide_taskbar = !c.general.hide_taskbar,
        Key::ClockOpens => {
            c.general.clock_opens = [
                wimac_config::ClockOpens::Notifications,
                wimac_config::ClockOpens::Today,
            ][index.min(1)]
        }
        Key::Workspaces => {
            c.general.workspaces = [
                wimac_config::Workspaces::Auto,
                wimac_config::Workspaces::Always,
                wimac_config::Workspaces::Never,
            ][index.min(2)]
        }
        Key::Island => c.island.enabled = !c.island.enabled,
        Key::Notifications => c.island.notifications = !c.island.notifications,
        Key::DesktopMenu => c.general.desktop_menu = !c.general.desktop_menu,
        Key::OpenConfig | Key::ExportDiagnostics | Key::OpenToday | Key::Quit => return false,
    }
    true
}

/// Pure: page height in DIPs.
pub fn page_height(sections: &[(&str, Vec<Row>)]) -> f32 {
    HEADER_H
        + sections
            .iter()
            .map(|(_, rows)| SECTION_H + rows.len() as f32 * ROW_H)
            .sum::<f32>()
        + PAD
}

/// A clickable part of the page.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hit {
    key: Key,
    /// Option index for choices; 0 for toggles/buttons.
    index: usize,
    rect: (f32, f32, f32, f32),
}

struct Data {
    gfx: Rc<Gfx>,
    surface: IDCompositionSurface,
    dpi: u32,
    dark: bool,
    glass: bool,
    accent: D2D1_COLOR_F,
    config: RefCell<Config>,
    config_file: PathBuf,
    hits: RefCell<Vec<Hit>>,
    /// Keyboard focus: index into the flat row list.
    focus: Cell<Option<usize>>,
    owner_thread: u32,
    name: Arc<Mutex<String>>,
    provider: IRawElementProviderSimple,
}

impl Data {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn rows(&self) -> Vec<Row> {
        sections(&self.config.borrow())
            .into_iter()
            .flat_map(|(_, r)| r)
            .collect()
    }

    fn post(&self, msg: u32) {
        // SAFETY: plain message to our own UI thread.
        let _ = unsafe { PostThreadMessageW(self.owner_thread, msg, WPARAM(0), LPARAM(0)) };
    }

    /// Change a setting, save config.toml (only that change, on top of the
    /// file as it is now), and ask the main loop to reload.
    fn change(&self, key: Key, index: usize) {
        if key == Key::Quit {
            // Ask the core to shut down cleanly: it stops the bar, restores
            // the taskbar if WiMac hid it, and exits.
            let core = std::env::current_exe()
                .ok()
                .map(|p| p.with_file_name("wimac.exe"))
                .filter(|p| p.is_file());
            let data = self.config_file.parent().map(std::path::Path::to_path_buf);
            let started = core.and_then(|core| {
                let mut cmd = std::process::Command::new(core);
                if let Some(d) = data {
                    cmd.arg("--data-dir").arg(d);
                }
                cmd.arg("--quit").spawn().ok()
            });
            if started.is_none() {
                crate::notice::report(
                    "Couldn't reach WiMac's core to quit; use Task Manager.".to_string(),
                );
            }
            return;
        }
        if key == Key::OpenToday {
            // Same path as Win+Alt+T.
            // SAFETY: plain message to our own UI thread.
            let _ = unsafe {
                PostThreadMessageW(
                    self.owner_thread,
                    windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY,
                    WPARAM(crate::today::HOTKEY_ID as usize),
                    LPARAM(0),
                )
            };
            return;
        }
        if key == Key::ExportDiagnostics {
            if let Err(e) = crate::diag::export_now(&self.config_file) {
                crate::notice::report(e);
            }
            return;
        }
        if key == Key::OpenConfig {
            let path = windows_core::HSTRING::from(self.config_file.as_os_str());
            // SAFETY: static verb/program and a path string that outlive the call.
            let _ = unsafe {
                windows::Win32::UI::Shell::ShellExecuteW(
                    None,
                    w!("open"),
                    w!("notepad.exe"),
                    &path,
                    None,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                )
            };
            return;
        }
        let mut on_disk = std::fs::read_to_string(&self.config_file)
            .ok()
            .and_then(|t| wimac_config::parse(&t).ok())
            .unwrap_or_else(|| self.config.borrow().clone());
        apply(&mut on_disk, key, index);
        if let Err(e) = wimac_config::save(&self.config_file, &on_disk) {
            crate::notice::report(format!("Couldn't save settings: {e}"));
            return;
        }
        *self.config.borrow_mut() = on_disk;
        let _ = self.draw();
        self.announce();
        self.post(WM_APP_CONFIG);
    }

    fn announce(&self) {
        let rows = self.rows();
        let text = match self.focus.get().and_then(|i| rows.get(i)) {
            Some(r) => {
                let value = match &r.control {
                    Control::Choice(o, s) => o[*s].to_string(),
                    Control::Toggle(b) => (if *b { "on" } else { "off" }).to_string(),
                    Control::Button(b) => format!("{b} button"),
                };
                format!("WiMac Settings: {}, {value}", r.label)
            }
            None => "WiMac Settings".into(),
        };
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = text;
        // SAFETY: valid provider for this live window.
        let _ =
            unsafe { UiaRaiseAutomationEvent(&self.provider, UIA_AutomationFocusChangedEventId) };
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let g = &self.gfx;
        let secs = sections(&self.config.borrow());
        let (w, h) = (WIDTH, page_height(&secs));
        let rgba = |hex: u32, a: f32| D2D1_COLOR_F {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a,
        };
        let fill_a = if self.glass { 0.86 } else { 1.0 };
        let (fill, stroke, text, secondary, control, card) = if self.dark {
            (
                rgba(0x202020, fill_a),
                rgba(0xFFFFFF, 0.08),
                rgba(0xFFFFFF, 1.0),
                rgba(0xFFFFFF, 0.72),
                rgba(0xFFFFFF, 0.08),
                rgba(0xFFFFFF, 0.05),
            )
        } else {
            (
                rgba(0xF3F3F3, fill_a),
                rgba(0x000000, 0.07),
                rgba(0x000000, 0.9),
                rgba(0x000000, 0.6),
                rgba(0x000000, 0.06),
                rgba(0xFFFFFF, 0.7),
            )
        };
        let on_accent = {
            let l = 0.2126 * self.accent.r + 0.7152 * self.accent.g + 0.0722 * self.accent.b;
            if l > 0.6 {
                rgba(0x000000, 0.9)
            } else {
                rgba(0xFFFFFF, 1.0)
            }
        };
        let mut hits = Vec::new();
        let focus = self.focus.get();
        let mut flat = 0usize;
        let mut offset = POINT::default();
        // SAFETY: paired BeginDraw/EndDraw; the context is used only in between.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / s,
                offset.y as f32 / s,
            ));
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            let rr = |l: f32, t: f32, r: f32, b: f32, rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: l,
                    top: t,
                    right: r,
                    bottom: b,
                },
                radiusX: rad,
                radiusY: rad,
            };
            let b = |c: &D2D1_COLOR_F| dc.CreateSolidColorBrush(c, None);
            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };
            let (text_b, sec_b, stroke_b) = (b(&text)?, b(&secondary)?, b(&stroke)?);
            let half = 0.5 / s;
            dc.FillRoundedRectangle(&rr(0.0, 0.0, w, h, 8.0), &b(&fill)?);
            dc.DrawRoundedRectangle(
                &rr(half, half, w - half, h - half, 8.0),
                &stroke_b,
                1.0 / s,
                None,
            );

            // Header: title and close button.
            let (tl, _, th) = g.layout("WiMac Settings", &g.large)?;
            dc.DrawTextLayout(
                at(PAD, HEADER_H / 2.0 - th / 2.0),
                &tl,
                &text_b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            let (cl, cw, ch) = g.layout(&GLYPH_CLOSE.to_string(), &g.icons)?;
            dc.DrawTextLayout(
                at(w - PAD - cw, HEADER_H / 2.0 - ch / 2.0),
                &cl,
                &sec_b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            let mut y = HEADER_H;
            for (title, rows) in &secs {
                let (sl, _, sh) = g.layout(title, &g.label)?;
                dc.DrawTextLayout(
                    at(PAD, y + SECTION_H - sh - 6.0),
                    &sl,
                    &sec_b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                y += SECTION_H;
                for row in rows {
                    // Row card.
                    dc.FillRoundedRectangle(
                        &rr(PAD - 8.0, y + 2.0, w - PAD + 8.0, y + ROW_H - 2.0, 6.0),
                        &b(&card)?,
                    );
                    if focus == Some(flat) {
                        dc.DrawRoundedRectangle(
                            &rr(PAD - 10.0, y, w - PAD + 10.0, y + ROW_H, 7.0),
                            &text_b,
                            2.0,
                            None,
                        );
                    }
                    let mid = y + ROW_H / 2.0;
                    let (ll, _, lh) = g.layout(row.label, &g.regular)?;
                    dc.DrawTextLayout(
                        at(PAD, mid - lh / 2.0),
                        &ll,
                        &text_b,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    match &row.control {
                        Control::Choice(options, selected) => {
                            // Segmented control, right-aligned.
                            let layouts = options
                                .iter()
                                .map(|o| g.layout(o, &g.regular))
                                .collect::<Result<Vec<_>>>()?;
                            let widths: Vec<f32> = layouts.iter().map(|l| l.1 + 22.0).collect();
                            let mut x = w - PAD - widths.iter().sum::<f32>();
                            dc.FillRoundedRectangle(
                                &rr(x - 2.0, mid - 15.0, w - PAD + 2.0, mid + 15.0, 6.0),
                                &b(&control)?,
                            );
                            for (i, ((l, lw, lh), sw)) in layouts.iter().zip(&widths).enumerate() {
                                let r = (x, mid - 13.0, x + sw, mid + 13.0);
                                let fg = if i == *selected {
                                    dc.FillRoundedRectangle(
                                        &rr(r.0, r.1, r.2, r.3, 5.0),
                                        &b(&self.accent)?,
                                    );
                                    b(&on_accent)?
                                } else {
                                    text_b.clone()
                                };
                                dc.DrawTextLayout(
                                    at(x + (sw - lw) / 2.0, mid - lh / 2.0),
                                    l,
                                    &fg,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                );
                                hits.push(Hit {
                                    key: row.key,
                                    index: i,
                                    rect: r,
                                });
                                x += sw;
                            }
                        }
                        Control::Toggle(on) => {
                            let r = (w - PAD - 40.0, mid - 10.0, w - PAD, mid + 10.0);
                            if *on {
                                dc.FillRoundedRectangle(
                                    &rr(r.0, r.1, r.2, r.3, 10.0),
                                    &b(&self.accent)?,
                                );
                            } else {
                                dc.DrawRoundedRectangle(
                                    &rr(r.0, r.1, r.2, r.3, 10.0),
                                    &sec_b,
                                    1.0,
                                    None,
                                );
                            }
                            let kx = if *on { r.2 - 10.0 } else { r.0 + 10.0 };
                            let knob = if *on { b(&on_accent)? } else { sec_b.clone() };
                            dc.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: at(kx, mid),
                                    radiusX: 6.0,
                                    radiusY: 6.0,
                                },
                                &knob,
                            );
                            hits.push(Hit {
                                key: row.key,
                                index: 0,
                                rect: (r.0 - 8.0, r.1 - 8.0, r.2 + 8.0, r.3 + 8.0),
                            });
                        }
                        Control::Button(label) => {
                            let (bl, bw, bh) = g.layout(label, &g.regular)?;
                            let r = (w - PAD - bw - 28.0, mid - 15.0, w - PAD, mid + 15.0);
                            dc.FillRoundedRectangle(&rr(r.0, r.1, r.2, r.3, 5.0), &b(&control)?);
                            dc.DrawRoundedRectangle(
                                &rr(r.0, r.1, r.2, r.3, 5.0),
                                &stroke_b,
                                1.0 / s,
                                None,
                            );
                            dc.DrawTextLayout(
                                at(r.0 + 14.0, mid - bh / 2.0),
                                &bl,
                                &text_b,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                            );
                            hits.push(Hit {
                                key: row.key,
                                index: 0,
                                rect: r,
                            });
                        }
                    }
                    y += ROW_H;
                    flat += 1;
                }
            }
            self.surface.EndDraw()?;
        }
        *self.hits.borrow_mut() = hits;
        self.gfx.commit()
    }

    fn click(&self, x: f32, y: f32) {
        if y < HEADER_H && x > WIDTH - PAD - 24.0 {
            self.post(WM_APP_SETTINGS_CLOSE);
            return;
        }
        let hit = self
            .hits
            .borrow()
            .iter()
            .find(|h| x >= h.rect.0 && x < h.rect.2 && y >= h.rect.1 && y < h.rect.3)
            .copied();
        if let Some(h) = hit {
            self.change(h.key, h.index);
        }
    }

    fn key(&self, vk: u16) {
        let rows = self.rows();
        let n = rows.len();
        // SAFETY: reads the current keyboard state; no preconditions.
        let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
        let focus = self.focus.get();
        if vk == VK_ESCAPE.0 {
            self.post(WM_APP_SETTINGS_CLOSE);
        } else if vk == VK_TAB.0 && n > 0 {
            let next = match focus {
                None => {
                    if shift {
                        n - 1
                    } else {
                        0
                    }
                }
                Some(i) => {
                    if shift {
                        (i + n - 1) % n
                    } else {
                        (i + 1) % n
                    }
                }
            };
            self.focus.set(Some(next));
            let _ = self.draw();
            self.announce();
        } else if let Some(row) = focus.and_then(|i| rows.get(i)) {
            match (&row.control, vk) {
                (Control::Choice(o, s), v) if v == VK_LEFT.0 && *s > 0 => {
                    self.change(row.key, s - 1)
                }
                (Control::Choice(o, s), v) if v == VK_RIGHT.0 && s + 1 < o.len() => {
                    self.change(row.key, s + 1)
                }
                (Control::Toggle(_) | Control::Button(_), v)
                    if v == VK_SPACE.0 || v == VK_RETURN.0 =>
                {
                    self.change(row.key, 0)
                }
                _ => {}
            }
        }
    }
}

/// Register the settings window class once per process.
pub fn register_class(hinst: HINSTANCE) -> Result<()> {
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        // SAFETY: loading a stock system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: fully initialised class with a static name.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err(windows_core::Error::from_thread());
    }
    Ok(())
}

/// The settings window. Dropping it destroys the window.
pub struct Settings {
    hwnd: HWND,
    _target: IDCompositionTarget,
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    data: *mut Data,
}

impl Settings {
    /// Open centred on `display`.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        gfx: Rc<Gfx>,
        backdrop: Option<&Backdrop>,
        display: &DisplayInfo,
        mode: Mode,
        accent: D2D1_COLOR_F,
        config: Config,
        config_file: PathBuf,
        owner_thread: u32,
    ) -> Result<Self> {
        let s = display.scale_factor();
        let h = page_height(&sections(&config));
        let size = ((WIDTH * s).round() as i32, (h * s).round() as i32);
        let work = display.work_area;
        let x = work.left + (work.width() as i32 - size.0) / 2;
        let y = work.top + (work.height() as i32 - size.1).max(0) / 2;
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                // APPWINDOW: reachable with Alt+Tab and the taskbar like any app.
                WS_EX_APPWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                w!("WiMac Settings"),
                WS_POPUP,
                x,
                y,
                size.0,
                size.1,
                None,
                None,
                None,
                None,
            )?
        };
        let dark = BOOL::from(mode == Mode::Dark);
        let corner = DWMWCP_ROUND;
        // SAFETY: pointers to live locals of the stated sizes; failures are cosmetic.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as _,
                size_of::<BOOL>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as _,
                size_of_val(&corner) as u32,
            );
        }
        // SAFETY: valid device/window; non-zero surface size.
        let (target, surface) = unsafe {
            let target = gfx.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gfx.dcomp.CreateVisual()?;
            let surface = gfx.dcomp.CreateSurface(
                size.0 as u32,
                size.1 as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
            (target, surface)
        };
        let backdrop_target = backdrop.and_then(|b| b.attach(hwnd).ok());
        let name = Arc::new(Mutex::new(String::from("WiMac Settings")));
        let data = Box::into_raw(Box::new(Data {
            gfx,
            surface,
            dpi: display.dpi,
            dark: mode == Mode::Dark,
            glass: backdrop_target.is_some(),
            accent,
            config: RefCell::new(config),
            config_file,
            hits: RefCell::new(Vec::new()),
            focus: Cell::new(None),
            owner_thread,
            provider: BarProvider::create(hwnd, name.clone()),
            name,
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            // Allowed: our process just received the click or hotkey.
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop_target,
            data,
        })
    }

    /// Bring the open window to the front.
    pub fn focus(&self) {
        // SAFETY: our own window.
        let _ = unsafe { SetForegroundWindow(self.hwnd) };
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        // SAFETY: clear USERDATA before destroying so the wndproc never sees a
        // dangling pointer; disconnect UIA; free the data last.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = UiaReturnRawElementProvider(self.hwnd, WPARAM(0), LPARAM(0), None);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.data));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: USERDATA is 0 or a live Data owned by the Settings window.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Data).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this window's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        // The header (except the close button) drags the window.
        WM_NCHITTEST => {
            let mut r = windows::Win32::Foundation::RECT::default();
            // SAFETY: valid window and out-pointer.
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r) };
            let s = d.scale();
            let x = ((lparam.0 & 0xFFFF) as i16 as i32 - r.left) as f32 / s;
            let y = (((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - r.top) as f32 / s;
            LRESULT(if y < HEADER_H && x < WIDTH - PAD - 30.0 {
                HTCAPTION
            } else {
                HTCLIENT
            } as isize)
        }
        WM_LBUTTONUP => {
            let s = d.scale();
            d.click(
                (lparam.0 & 0xFFFF) as i16 as f32 / s,
                ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s,
            );
            LRESULT(0)
        }
        WM_KEYDOWN => {
            d.key(wparam.0 as u16);
            LRESULT(0)
        }
        WM_CLOSE => {
            d.post(WM_APP_SETTINGS_CLOSE);
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_reflects_config() {
        let mut c = Config::default();
        c.appearance.theme = Theme::Dark;
        c.dock.auto_hide = AutoHide::Never;
        c.general.workspaces = wimac_config::Workspaces::Never;
        let s = sections(&c);
        assert_eq!(s.len(), 5);
        assert_eq!(s[2].0, "Bar and widgets");
        assert_eq!(s[2].1[1].key, Key::ClockOpens);
        assert_eq!(
            s[2].1[0].control,
            Control::Choice(vec!["Auto", "Always", "Never"], 2)
        );
        assert_eq!(
            s[0].1[0].control,
            Control::Choice(vec!["System", "Light", "Dark"], 2)
        );
        assert_eq!(
            s[1].1[1].control,
            Control::Choice(vec!["Smart", "Always", "Never"], 2)
        );
        assert_eq!(
            s[0].1[1].control,
            Control::Choice(ACCENTS.iter().map(|a| a.0).collect(), 0)
        );
    }

    #[test]
    fn apply_changes_exactly_one_setting() {
        let mut c = Config::default();
        let before = c.clone();
        assert!(apply(&mut c, Key::Theme, 1));
        assert_eq!(c.appearance.theme, Theme::Light);
        assert_eq!(c.dock, before.dock, "other sections untouched");
        assert!(apply(&mut c, Key::Accent, 3));
        assert_eq!(c.appearance.accent, "#E3008C");
        assert!(apply(&mut c, Key::Transparency, 0));
        assert!(!c.appearance.transparency);
        assert!(apply(&mut c, Key::Notifications, 0));
        assert!(!c.island.notifications);
        assert!(
            !apply(&mut c, Key::ExportDiagnostics, 0)
                && !apply(&mut c, Key::OpenConfig, 0)
                && !apply(&mut c, Key::Quit, 0),
            "actions are not settings"
        );
        // Out-of-range indexes clamp instead of panicking.
        assert!(apply(&mut c, Key::Motion, 99));
        assert_eq!(c.appearance.motion, Motion::Full);
    }

    #[test]
    fn page_fits_a_1080p_screen() {
        assert!(page_height(&sections(&Config::default())) < 900.0);
    }
}
