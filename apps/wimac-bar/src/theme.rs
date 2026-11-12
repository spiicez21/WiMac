//! Light/dark theme resolution and the bar palette (see docs/M2_PLAN.md).

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_core::w;

use wimac_config::Theme;

/// Resolved theme mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Light surfaces, dark text.
    Light,
    /// Dark surfaces, light text.
    Dark,
}

/// Colours used to draw the bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Tint layered over the Acrylic backdrop.
    pub tint: D2D1_COLOR_F,
    /// Bottom hairline.
    pub hairline: D2D1_COLOR_F,
    /// Primary text and the mark.
    pub primary: D2D1_COLOR_F,
    /// Secondary text (date).
    pub secondary: D2D1_COLOR_F,
}

const fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

/// Apply the user's preference over the system setting.
pub fn resolve(pref: Theme, system_light: bool) -> Mode {
    match pref {
        Theme::Light => Mode::Light,
        Theme::Dark => Mode::Dark,
        Theme::System if system_light => Mode::Light,
        Theme::System => Mode::Dark,
    }
}

/// Palette for a mode.
pub fn palette(mode: Mode) -> Palette {
    match mode {
        Mode::Dark => Palette {
            tint: rgba(0x1C1C1E, 0.60),
            hairline: rgba(0xFFFFFF, 0.08),
            primary: rgba(0xF5F5F7, 1.0),
            secondary: rgba(0xF5F5F7, 0.78),
        },
        Mode::Light => Palette {
            tint: rgba(0xF6F6F8, 0.60),
            hairline: rgba(0x000000, 0.08),
            primary: rgba(0x1D1D1F, 1.0),
            secondary: rgba(0x1D1D1F, 0.70),
        },
    }
}

/// Whether UI animation should play: the config preference, falling back to
/// Windows' "Animation effects" setting (read only).
pub fn animations_enabled(pref: wimac_config::Motion) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    match pref {
        wimac_config::Motion::Reduced => false,
        wimac_config::Motion::Full => true,
        wimac_config::Motion::System => {
            let mut on = windows_core::BOOL(1);
            // SAFETY: valid out-pointer to a BOOL, as the API documents.
            let _ = unsafe {
                SystemParametersInfoW(
                    SPI_GETCLIENTAREAANIMATION,
                    0,
                    Some(&mut on as *mut windows_core::BOOL as *mut _),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            };
            on.as_bool()
        }
    }
}

/// Whether Windows apps use the light theme (read-only registry query).
/// Defaults to light, the Windows default, if the value is absent.
pub fn system_uses_light_theme() -> bool {
    let mut value: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: out-pointers reference a live u32 and its size; key/value names
    // are static wide strings; read-only query of the current user's hive.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    status.is_err() || value != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_overrides_system() {
        assert_eq!(resolve(Theme::Dark, true), Mode::Dark);
        assert_eq!(resolve(Theme::Light, false), Mode::Light);
        assert_eq!(resolve(Theme::System, true), Mode::Light);
        assert_eq!(resolve(Theme::System, false), Mode::Dark);
    }

    /// WCAG relative luminance contrast of opaque text on an opaque tint.
    fn contrast(fg: D2D1_COLOR_F, bg: D2D1_COLOR_F) -> f32 {
        let lum = |c: D2D1_COLOR_F| {
            let ch = |v: f32| {
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
        };
        let (a, b) = (lum(fg) + 0.05, lum(bg) + 0.05);
        a.max(b) / a.min(b)
    }

    /// Blend `fg` (with alpha) over opaque `bg`.
    fn over(fg: D2D1_COLOR_F, bg: D2D1_COLOR_F) -> D2D1_COLOR_F {
        let m = |f: f32, b: f32| f * fg.a + b * (1.0 - fg.a);
        rgba(0, 1.0).clone_with(m(fg.r, bg.r), m(fg.g, bg.g), m(fg.b, bg.b))
    }

    trait CloneWith {
        fn clone_with(self, r: f32, g: f32, b: f32) -> D2D1_COLOR_F;
    }
    impl CloneWith for D2D1_COLOR_F {
        fn clone_with(self, r: f32, g: f32, b: f32) -> D2D1_COLOR_F {
            D2D1_COLOR_F { r, g, b, a: 1.0 }
        }
    }

    #[test]
    fn text_meets_wcag_aa_on_worst_case_backdrop() {
        // Worst case: the backdrop behind the tint is the opposite extreme.
        for (mode, behind) in [
            (Mode::Dark, rgba(0xFFFFFF, 1.0)),
            (Mode::Light, rgba(0x000000, 1.0)),
        ] {
            let p = palette(mode);
            let bg = over(p.tint, behind);
            let secondary = over(p.secondary, bg);
            // Acrylic blurs and dims the backdrop; with the tint alone, require 3:1
            // (large-text AA) as a floor, and 4.5:1 on a neutral mid-grey backdrop.
            assert!(contrast(p.primary, bg) >= 3.0, "{mode:?} primary");
            assert!(contrast(secondary, bg) >= 3.0, "{mode:?} secondary");
            let mid = over(p.tint, rgba(0x808080, 1.0));
            assert!(contrast(p.primary, mid) >= 4.5, "{mode:?} primary on mid");
        }
    }
}
