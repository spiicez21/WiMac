//! Versioned, validated WiMac configuration.
//!
//! The config is human-editable TOML. Loading never fails hard: a missing file
//! yields defaults, and an invalid file is preserved as a timestamped backup
//! before defaults are written in its place (see `docs/ARCHITECTURE.md` §8).

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Schema version written by this build.
pub const CURRENT_VERSION: u32 = 1;

/// Root configuration document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Schema version; used for migration.
    pub version: u32,
    /// Core behaviour.
    pub general: General,
    /// Look and feel.
    pub appearance: Appearance,
    /// Logging.
    pub log: Log,
    /// Dock. Added within schema v1: absent sections take defaults.
    pub dock: Dock,
    /// Media island.
    pub island: Island,
    /// Modules (out-of-process plugins, ADR-016), as `[[module]]` tables.
    /// None run unless listed here with `enabled = true`.
    pub module: Vec<ModuleConfig>,
}

/// One module entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModuleConfig {
    /// Short id: lowercase letters, digits, `-` and `_`.
    pub id: String,
    /// Full path to the module's executable.
    pub path: String,
    /// Start it with WiMac.
    pub enabled: bool,
    /// Capabilities the user allows, e.g. `["bar.item", "notice"]`.
    pub capabilities: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            general: General::default(),
            appearance: Appearance::default(),
            log: Log::default(),
            dock: Dock::default(),
            island: Island::default(),
            module: Vec::new(),
        }
    }
}

/// Core behaviour settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Start with optional modules and effects disabled.
    pub safe_mode: bool,
    /// Hide the Windows taskbar while WiMac runs (opt-in; restored on quit,
    /// crash and safe mode; see ADR-015).
    pub hide_taskbar: bool,
    /// Virtual-desktop indicator in the bar.
    pub workspaces: Workspaces,
    /// What clicking the clock opens.
    pub clock_opens: ClockOpens,
    /// "WiMac widgets" in the desktop right-click menu (opt-in).
    pub desktop_menu: bool,
}

/// What clicking the clock in the bar opens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClockOpens {
    /// Windows' notification centre (unchanged default).
    #[default]
    Notifications,
    /// WiMac's Today panel: calendar and system figures.
    Today,
}

/// When the bar shows the virtual-desktop indicator.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Workspaces {
    /// Only with more than one desktop.
    #[default]
    Auto,
    /// Always, even with one desktop (shows the "+" to add one).
    Always,
    /// Never.
    Never,
}

/// Visual settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    /// Colour theme.
    pub theme: Theme,
    /// Animation preference.
    pub motion: Motion,
    /// Accent colour: `"system"` (Windows' accent) or `"#RRGGBB"`.
    pub accent: String,
    /// Frosted-glass surfaces (still off when Windows transparency is off).
    pub transparency: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            motion: Motion::default(),
            accent: "system".into(),
            transparency: true,
        }
    }
}

/// Media island settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Island {
    /// Show the media island.
    pub enabled: bool,
    /// Show new notifications in the island.
    pub notifications: bool,
    /// Volume, charging and low-battery cards in the island.
    pub status: bool,
    /// Microphone and camera in-use dots on the island.
    pub privacy: bool,
    /// Liquid-glass rim light and motion sheen on the island (GPU shader).
    pub glass: bool,
}

impl Default for Island {
    fn default() -> Self {
        Self {
            enabled: true,
            notifications: true,
            status: true,
            privacy: true,
            glass: true,
        }
    }
}

/// Pure: parse `"#RRGGBB"` into (r, g, b); `None` for anything else
/// (including `"system"`).
pub fn parse_hex_color(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// Colour theme preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Follow the Windows app theme.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// Animation preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Motion {
    /// Follow the Windows "Animation effects" setting.
    #[default]
    System,
    /// Minimise animation.
    Reduced,
    /// Full animation.
    Full,
}

/// Dock settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    /// Show the dock.
    pub enabled: bool,
    /// Paths of pinned apps (executables or shortcuts), left to right.
    pub pinned: Vec<String>,
    /// `false` until the user edits pins: an uncustomised, empty list means
    /// the built-in defaults; once customised, empty really means no pins.
    pub customized: bool,
    /// When the dock slides out of the way.
    pub auto_hide: AutoHide,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            enabled: true,
            pinned: Vec::new(),
            customized: false,
            auto_hide: AutoHide::default(),
        }
    }
}

/// Dock auto-hide behaviour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoHide {
    /// Hide only while a window overlaps the dock.
    #[default]
    Smart,
    /// Hide unless the pointer is on it.
    Always,
    /// Never hide.
    Never,
}

/// Logging settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Log {
    /// Minimum level written to the log file.
    pub level: LogLevel,
}

/// Log verbosity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Errors only.
    Error,
    /// Warnings and errors.
    Warn,
    /// Normal operation.
    #[default]
    Info,
    /// Developer detail.
    Debug,
    /// Everything.
    Trace,
}

/// Why a config could not be used.
#[derive(Debug)]
pub enum ConfigError {
    /// Filesystem error.
    Io(io::Error),
    /// Not valid TOML, or values of the wrong type.
    Parse(String),
    /// `version` is missing, zero, or newer than this build understands.
    UnsupportedVersion(u32),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "config I/O error: {e}"),
            Self::Parse(e) => write!(f, "config is invalid: {e}"),
            Self::UnsupportedVersion(v) => write!(
                f,
                "config version {v} is not supported (expected 1..={CURRENT_VERSION})"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<io::Error> for ConfigError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// How [`load_or_recover`] obtained the config.
#[derive(Debug)]
pub enum LoadStatus {
    /// The file existed and was valid.
    Loaded,
    /// No file existed; defaults were written.
    CreatedDefault,
    /// The file was invalid; it was moved to `backup` and defaults were written.
    Recovered {
        /// Where the invalid file was preserved.
        backup: PathBuf,
        /// What was wrong with it.
        reason: ConfigError,
    },
}

/// Parse and validate config text, migrating older schema versions.
pub fn parse(text: &str) -> Result<Config, ConfigError> {
    let table: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| ConfigError::Parse(e.to_string()))?;
    let version = match table.get("version") {
        Some(toml::Value::Integer(v)) => u32::try_from(*v).unwrap_or(0),
        Some(_) => return Err(ConfigError::Parse("`version` must be an integer".into())),
        None => 0,
    };
    let table = migrate(table, version)?;
    table
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Parse(e.to_string()))
}

/// Upgrade an older document to [`CURRENT_VERSION`]. Each future schema bump
/// adds one arm that rewrites `table` and falls through to the next.
fn migrate(table: toml::Table, version: u32) -> Result<toml::Table, ConfigError> {
    match version {
        CURRENT_VERSION => Ok(table),
        other => Err(ConfigError::UnsupportedVersion(other)),
    }
}

/// Serialize a config to TOML text.
pub fn to_toml(config: &Config) -> String {
    // Serialising plain structs and enums cannot fail.
    toml::to_string_pretty(config).unwrap_or_default()
}

/// Write `config` atomically: temp file, flush to disk, then rename over `path`.
pub fn save(path: &Path, config: &Config) -> Result<(), ConfigError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(to_toml(config).as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Load the config at `path`, never failing on bad content.
///
/// I/O errors other than "not found" are returned, because silently replacing a
/// file we could not read (for example, locked or access denied) could lose data.
pub fn load_or_recover(path: &Path) -> Result<(Config, LoadStatus), ConfigError> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    load_or_recover_at(path, stamp)
}

/// [`load_or_recover`] with an explicit backup timestamp, for tests.
pub fn load_or_recover_at(path: &Path, stamp: u64) -> Result<(Config, LoadStatus), ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let config = Config::default();
            save(path, &config)?;
            return Ok((config, LoadStatus::CreatedDefault));
        }
        Err(e) if e.kind() == io::ErrorKind::InvalidData => String::new(), // not UTF-8
        Err(e) => return Err(e.into()),
    };
    let result = if text.is_empty() && fs::metadata(path)?.len() > 0 {
        Err(ConfigError::Parse("file is not valid UTF-8".into()))
    } else {
        parse(&text)
    };
    match result {
        Ok(config) => Ok((config, LoadStatus::Loaded)),
        Err(reason) => {
            let backup = backup_path(path, stamp);
            fs::rename(path, &backup)?;
            let config = Config::default();
            save(path, &config)?;
            Ok((config, LoadStatus::Recovered { backup, reason }))
        }
    }
}

/// `config.toml` → `config.toml.invalid-<stamp>.bak`, adding `-N` if taken.
fn backup_path(path: &Path, stamp: u64) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".into());
    let mut candidate = path.with_file_name(format!("{name}.invalid-{stamp}.bak"));
    let mut n = 1;
    while candidate.exists() {
        candidate = path.with_file_name(format!("{name}.invalid-{stamp}-{n}.bak"));
        n += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh, empty directory under the system temp dir.
    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wimac-config-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn defaults_round_trip() {
        let c = Config::default();
        assert_eq!(parse(&to_toml(&c)).expect("parse"), c);
    }

    #[test]
    fn partial_file_fills_defaults() {
        let c = parse("version = 1\n[appearance]\ntheme = \"dark\"\n").expect("parse");
        assert_eq!(c.appearance.theme, Theme::Dark);
        assert_eq!(c.appearance.motion, Motion::System);
        assert_eq!(c.log.level, LogLevel::Info);
    }

    #[test]
    fn appearance_and_island_defaults_and_hex_colours() {
        let c = parse("version = 1\n").expect("parse");
        assert_eq!(c.appearance.accent, "system");
        assert!(c.appearance.transparency && c.island.enabled && c.island.notifications);
        let c = parse("version = 1\n[appearance]\naccent = \"#8764B8\"\ntransparency = false\n[island]\nnotifications = false\n").expect("parse");
        assert_eq!(
            parse_hex_color(&c.appearance.accent),
            Some((0x87, 0x64, 0xB8))
        );
        assert!(!c.appearance.transparency && !c.island.notifications && c.island.enabled);
        assert_eq!(parse_hex_color("system"), None);
        assert_eq!(parse_hex_color("#12345"), None);
        assert_eq!(parse_hex_color("#GGGGGG"), None);
    }

    #[test]
    fn modules_are_listed_as_tables() {
        assert!(parse("version = 1\n").expect("parse").module.is_empty());
        let c = parse(
            r#"version = 1
[[module]]
id = "pomodoro"
path = 'C:\m\p.exe'
enabled = true
capabilities = ["bar.item"]
"#,
        )
        .expect("parse");
        assert_eq!(c.module[0].path, r"C:\m\p.exe");
        assert_eq!(c.module.len(), 1);
        assert_eq!(c.module[0].id, "pomodoro");
        assert!(c.module[0].enabled);
        assert_eq!(c.module[0].capabilities, ["bar.item"]);
    }

    #[test]
    fn dock_section_is_optional_and_parsed() {
        let c = parse("version = 1\n").expect("parse");
        assert!(c.dock.enabled && c.dock.pinned.is_empty());
        assert_eq!(c.dock.auto_hide, AutoHide::Smart);
        let c = parse("version = 1\n[dock]\nauto_hide = \"always\"\n").expect("parse");
        assert_eq!(c.dock.auto_hide, AutoHide::Always);
        assert!(parse("version = 1\n[dock]\nauto_hide = \"sometimes\"\n").is_err());
        let c =
            parse("version = 1\n[dock]\nenabled = false\npinned = ['C:\\a.exe']\n").expect("parse");
        assert!(!c.dock.enabled);
        assert_eq!(c.dock.pinned, [r"C:\a.exe"]);
    }

    #[test]
    fn rejects_bad_values_and_versions() {
        assert!(matches!(
            parse("version = 1\n[appearance]\ntheme = \"pink\""),
            Err(ConfigError::Parse(_))
        ));
        assert!(matches!(
            parse("version = 1\n[general]\nsafe_mode = \"yes\""),
            Err(ConfigError::Parse(_))
        ));
        assert!(matches!(
            parse("version = 99"),
            Err(ConfigError::UnsupportedVersion(99))
        ));
        assert!(matches!(
            parse("[general]"),
            Err(ConfigError::UnsupportedVersion(0))
        ));
        assert!(matches!(
            parse("version = \"1\""),
            Err(ConfigError::Parse(_))
        ));
        assert!(matches!(parse("not = [toml"), Err(ConfigError::Parse(_))));
    }

    #[test]
    fn missing_file_creates_defaults() {
        let path = temp_dir("missing").join("config.toml");
        let (c, status) = load_or_recover_at(&path, 1).expect("load");
        assert_eq!(c, Config::default());
        assert!(matches!(status, LoadStatus::CreatedDefault));
        assert!(path.exists());
    }

    #[test]
    fn valid_file_is_loaded_unchanged() {
        let path = temp_dir("valid").join("config.toml");
        let text = "version = 1\n[general]\nsafe_mode = true\n";
        fs::write(&path, text).expect("write");
        let (c, status) = load_or_recover_at(&path, 1).expect("load");
        assert!(c.general.safe_mode);
        assert!(matches!(status, LoadStatus::Loaded));
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            text,
            "file untouched"
        );
    }

    #[test]
    fn invalid_file_is_backed_up_then_replaced() {
        let dir = temp_dir("invalid");
        let path = dir.join("config.toml");
        fs::write(&path, "version = 1\ntheme = [").expect("write");
        let (c, status) = load_or_recover_at(&path, 42).expect("load");
        assert_eq!(c, Config::default());
        let LoadStatus::Recovered { backup, .. } = status else {
            panic!("expected recovery")
        };
        assert_eq!(backup, dir.join("config.toml.invalid-42.bak"));
        assert_eq!(
            fs::read_to_string(&backup).expect("backup"),
            "version = 1\ntheme = ["
        );
        assert_eq!(
            parse(&fs::read_to_string(&path).expect("new")).expect("valid"),
            c
        );

        // A second recovery with the same stamp must not overwrite the first backup.
        fs::write(&path, "garbage").expect("write");
        let (_, status) = load_or_recover_at(&path, 42).expect("load");
        let LoadStatus::Recovered { backup, .. } = status else {
            panic!("expected recovery")
        };
        assert_eq!(backup, dir.join("config.toml.invalid-42-1.bak"));
    }

    #[test]
    fn non_utf8_file_is_recovered() {
        let path = temp_dir("binary").join("config.toml");
        fs::write(&path, [0xFF, 0xFE, 0x00, 0x80]).expect("write");
        let (_, status) = load_or_recover_at(&path, 7).expect("load");
        assert!(matches!(status, LoadStatus::Recovered { .. }));
    }

    #[test]
    fn save_is_atomic_and_leaves_no_temp_file() {
        let dir = temp_dir("save");
        let path = dir.join("nested").join("config.toml");
        let mut c = Config::default();
        c.log.level = LogLevel::Debug;
        save(&path, &c).expect("save");
        save(&path, &c).expect("overwrite");
        assert_eq!(
            parse(&fs::read_to_string(&path).expect("read")).expect("parse"),
            c
        );
        assert!(!path.with_extension("toml.tmp").exists());
    }
}
