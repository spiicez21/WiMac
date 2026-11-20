//! Installed applications for the launcher and the dock: the shell's Apps
//! folder (`shell:AppsFolder`), the same list as Start's "All apps". It covers
//! desktop apps and Store (packaged) apps alike, each with a launchable path
//! of the form `shell:AppsFolder\<parsing name>`.
//!
//! Enumeration runs on a background thread (it can take a moment); ranking is
//! pure and tested.

use std::sync::{Arc, Mutex};

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
    SHCreateItemFromParsingName, SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING,
};

/// One installed app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    /// Display name, e.g. "Calculator".
    pub name: String,
    /// Launchable shell path, `shell:AppsFolder\<parsing name>`.
    pub path: String,
}

/// Prefix that turns an Apps-folder parsing name into a launchable path.
pub const APPS_FOLDER: &str = r"shell:AppsFolder\";

/// Pure: relevance of `name` for `query` (higher is better), or `None` when
/// it does not match. Case-insensitive. Whole-name prefix > word-start
/// prefix > word-initials ("vsc") > letters in order.
pub fn score(name: &str, query: &str) -> Option<u32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let n = name.to_lowercase();
    // Shorter names rank higher within a tier.
    let len_bonus = 100u32.saturating_sub(n.chars().count() as u32);
    if n.starts_with(&q) {
        return Some(4000 + len_bonus);
    }
    let words: Vec<&str> = n
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|w| w.starts_with(&q)) {
        return Some(3000 + len_bonus);
    }
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if initials.starts_with(&q) {
        return Some(2000 + len_bonus);
    }
    let mut chars = n.chars();
    q.chars()
        .all(|qc| chars.any(|nc| nc == qc))
        .then_some(1000 + len_bonus)
}

/// Pure: the best `limit` matches, best first, ties broken alphabetically.
pub fn search<'a>(apps: &'a [AppEntry], query: &str, limit: usize) -> Vec<&'a AppEntry> {
    let mut hits: Vec<(u32, &AppEntry)> = apps
        .iter()
        .filter_map(|a| score(&a.name, query).map(|s| (s, a)))
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    hits.into_iter().take(limit).map(|(_, a)| a).collect()
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: valid item; the returned string is freed exactly once.
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Enumerate the Apps folder on the current thread (COM must be initialised).
pub fn enumerate() -> Vec<AppEntry> {
    let mut out = Vec::new();
    // SAFETY: shell COM calls on a thread with COM initialised; every
    // interface is released on drop.
    unsafe {
        let Ok(folder) =
            SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
        else {
            return out;
        };
        let Ok(list) =
            folder.BindToHandler::<_, IEnumShellItems>(None::<&IBindCtx>, &BHID_EnumItems)
        else {
            return out;
        };
        loop {
            let mut items = [None];
            if list.Next(&mut items, None).is_err() {
                break;
            }
            let Some(item) = items[0].take() else { break };
            let (Some(name), Some(parsing)) = (
                display_name(&item, SIGDN_NORMALDISPLAY),
                display_name(&item, SIGDN_PARENTRELATIVEPARSING),
            ) else {
                continue;
            };
            if !name.is_empty() {
                out.push(AppEntry {
                    name,
                    path: format!("{APPS_FOLDER}{parsing}"),
                });
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out.dedup_by(|a, b| a.path == b.path);
    out
}

/// Pure: is this a launchable Apps-folder path?
pub fn is_apps_folder_path(path: &str) -> bool {
    path.len() > APPS_FOLDER.len() && path[..APPS_FOLDER.len()].eq_ignore_ascii_case(APPS_FOLDER)
}

/// Display name of an Apps-folder (or any shell) path, e.g. "Calculator".
pub fn shell_display_name(path: &str) -> Option<String> {
    let wide = windows_core::HSTRING::from(path);
    // SAFETY: valid path; COM is initialised on the calling (UI) thread.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()? };
    display_name(&item, SIGDN_NORMALDISPLAY).filter(|n| !n.is_empty())
}

/// The app list, filled in by a background thread.
#[derive(Clone, Default)]
pub struct AppIndex {
    apps: Arc<Mutex<Vec<AppEntry>>>,
}

impl AppIndex {
    /// Start indexing on a background thread (its own STA for the shell).
    pub fn start() -> Self {
        let index = Self::default();
        let target = index.apps.clone();
        let _ = std::thread::Builder::new()
            .name("wimac-apps-index".into())
            .spawn(move || {
                // SAFETY: this thread's own apartment, balanced below.
                if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() {
                    return;
                }
                let apps = enumerate();
                *target.lock().unwrap_or_else(|p| p.into_inner()) = apps;
                // SAFETY: balances CoInitializeEx; all COM objects are dropped.
                unsafe { CoUninitialize() };
            });
        index
    }

    /// The best matches for `query` (cloned, so the lock is not held).
    pub fn search(&self, query: &str, limit: usize) -> Vec<AppEntry> {
        let apps = self.apps.lock().unwrap_or_else(|p| p.into_inner());
        search(&apps, query, limit).into_iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> AppEntry {
        AppEntry {
            name: name.into(),
            path: format!("{APPS_FOLDER}{name}"),
        }
    }

    #[test]
    fn recognises_apps_folder_paths() {
        assert!(is_apps_folder_path(
            r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        ));
        assert!(is_apps_folder_path(r"SHELL:appsfolder\x"));
        assert!(!is_apps_folder_path(r"shell:AppsFolder\"));
        assert!(!is_apps_folder_path(r"C:\Windows\notepad.exe"));
    }

    #[test]
    fn ranking_tiers() {
        let prefix = score("Calculator", "calc").unwrap();
        let word = score("Windows Calculator", "calc").unwrap();
        let initials = score("Visual Studio Code", "vsc").unwrap();
        let fuzzy = score("Calculator", "clc").unwrap();
        assert!(prefix > word && word > initials && initials > fuzzy);
        assert_eq!(score("Calculator", "xyz"), None);
        assert_eq!(score("Calculator", "  "), None);
    }

    #[test]
    fn search_orders_and_limits() {
        let apps = vec![
            app("Visual Studio Code"),
            app("Notepad"),
            app("Calculator"),
            app("Camera"),
        ];
        let hits: Vec<_> = search(&apps, "ca", 10)
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(
            hits,
            ["Camera", "Calculator"],
            "shorter name first within a tier"
        );
        let hits: Vec<_> = search(&apps, "vs", 1)
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(hits, ["Visual Studio Code"]);
    }

    #[test]
    fn live_apps_folder_lists_something() {
        // SAFETY: test-thread apartment, balanced below.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let apps = enumerate();
        assert!(
            !apps.is_empty(),
            "Apps folder should not be empty on Windows"
        );
        assert!(apps.iter().all(|a| a.path.starts_with(APPS_FOLDER)));
    }
}
