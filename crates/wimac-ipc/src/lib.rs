//! The WiMac module protocol (ADR-016).
//!
//! A module is a separate program. It talks to WiMac over a per-module named
//! pipe that only the current user can open. Each frame is a 4-byte
//! little-endian length followed by that many bytes of UTF-8 JSON, at most
//! [`MAX_FRAME`]. Messages carry an `id` and a `type`; unknown fields are
//! ignored, and an unknown `type` fails to parse (the host answers with
//! `error`).
//!
//! Everything here except [`pipe`] is pure and platform-independent.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub mod pipe;

/// Protocol version spoken by this crate.
pub const CONTRACT: u32 = 1;
/// Largest frame payload, in bytes.
pub const MAX_FRAME: usize = 64 * 1024;
/// Most bar items one module may show.
pub const MAX_ITEMS: usize = 3;
/// Command-line flag that tells a module which pipe to connect to.
pub const PIPE_ARG: &str = "--wimac-pipe";

/// Capability: show items in the bar.
pub const CAP_BAR_ITEM: &str = "bar.item";
/// Capability: show a notice.
pub const CAP_NOTICE: &str = "notice";
/// Capability: show a live activity in the island (the notch).
pub const CAP_ISLAND: &str = "island";

/// Messages a module sends to WiMac.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToHost {
    /// First message: who the module is and what it wants to do.
    Hello {
        /// Protocol version the module speaks.
        contract: u32,
        /// Display name.
        name: String,
        /// Module's own version.
        version: String,
        /// Requested capabilities, e.g. `"bar.item"`.
        #[serde(default)]
        capabilities: Vec<String>,
    },
    /// Show or update a bar item.
    #[serde(rename = "item.set")]
    ItemSet {
        /// Stable key, unique within the module.
        key: String,
        /// Short text shown in the bar.
        text: String,
        /// Longer text for the tooltip and screen readers.
        #[serde(default)]
        tooltip: Option<String>,
    },
    /// Remove a bar item.
    #[serde(rename = "item.remove")]
    ItemRemove {
        /// Key of the item.
        key: String,
    },
    /// Show a short notice.
    Notice {
        /// Text of the notice.
        text: String,
    },
    /// Show a live activity in the island while nothing is playing.
    #[serde(rename = "activity.set")]
    ActivitySet {
        /// Short text, e.g. "Focus 18:42".
        text: String,
    },
    /// Remove this module's live activity.
    #[serde(rename = "activity.clear")]
    ActivityClear,
}

/// Messages WiMac sends to a module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToModule {
    /// Reply to `hello`: the capabilities the user granted.
    Welcome {
        /// Protocol version WiMac speaks.
        contract: u32,
        /// Granted capabilities (a subset of those requested).
        granted: Vec<String>,
    },
    /// The user clicked one of the module's bar items.
    Click {
        /// Key of the item.
        key: String,
    },
    /// WiMac is stopping: exit within 3 seconds.
    Shutdown,
    /// A message was rejected.
    Error {
        /// Why.
        message: String,
    },
}

/// A message with its request id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    /// Sender-chosen id, echoed in replies where relevant.
    #[serde(default)]
    pub id: u64,
    /// The message.
    #[serde(flatten)]
    pub msg: T,
}

/// Protocol errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    /// Frame larger than [`MAX_FRAME`].
    TooLarge(usize),
    /// Not valid JSON or not a known message.
    Malformed(String),
    /// Well-formed but not allowed (bad key, too long, missing capability…).
    Invalid(String),
    /// More messages than the rate limit allows.
    RateLimited,
    /// The pipe closed or an OS call failed.
    Io(String),
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(n) => write!(f, "frame of {n} bytes exceeds {MAX_FRAME}"),
            Self::Malformed(e) => write!(f, "malformed message: {e}"),
            Self::Invalid(e) => write!(f, "invalid message: {e}"),
            Self::RateLimited => write!(f, "too many messages"),
            Self::Io(e) => write!(f, "pipe: {e}"),
        }
    }
}

impl std::error::Error for IpcError {}

/// Pure: encode a message as one frame (length prefix + JSON).
pub fn encode<T: Serialize>(id: u64, msg: &T) -> Result<Vec<u8>, IpcError> {
    let mut value = serde_json::to_value(msg).map_err(|e| IpcError::Malformed(e.to_string()))?;
    if let Some(o) = value.as_object_mut() {
        o.insert("id".into(), id.into());
    }
    let body = serde_json::to_vec(&value).map_err(|e| IpcError::Malformed(e.to_string()))?;
    if body.len() > MAX_FRAME {
        return Err(IpcError::TooLarge(body.len()));
    }
    let mut out = (body.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&body);
    Ok(out)
}

/// Pure: the payload length announced by a 4-byte header.
pub fn frame_len(header: [u8; 4]) -> Result<usize, IpcError> {
    let n = u32::from_le_bytes(header) as usize;
    if n > MAX_FRAME {
        Err(IpcError::TooLarge(n))
    } else {
        Ok(n)
    }
}

/// Pure: decode one frame's payload.
pub fn decode<T: for<'de> Deserialize<'de>>(payload: &[u8]) -> Result<Envelope<T>, IpcError> {
    if payload.len() > MAX_FRAME {
        return Err(IpcError::TooLarge(payload.len()));
    }
    serde_json::from_slice(payload).map_err(|e| IpcError::Malformed(e.to_string()))
}

/// Pure: is `key` a valid item key? 1-32 chars of `a-z 0-9 - _`.
pub fn valid_key(key: &str) -> bool {
    (1..=32).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Pure: check a module message against the protocol limits and the
/// module's `granted` capabilities. `items` is how many bar items the
/// module currently shows.
pub fn validate(msg: &ToHost, granted: &[String], items: usize) -> Result<(), IpcError> {
    let has = |cap: &str| granted.iter().any(|g| g == cap);
    let chars = |s: &str| s.chars().count();
    let no_control = |s: &str| !s.chars().any(char::is_control);
    match msg {
        ToHost::Hello { name, version, .. } => {
            if chars(name) == 0 || chars(name) > 40 || chars(version) > 20 {
                return Err(IpcError::Invalid("name or version length".into()));
            }
        }
        ToHost::ItemSet { key, text, tooltip } => {
            if !has(CAP_BAR_ITEM) {
                return Err(IpcError::Invalid("bar.item not granted".into()));
            }
            if !valid_key(key) {
                return Err(IpcError::Invalid(format!("bad key {key:?}")));
            }
            if chars(text) == 0 || chars(text) > 24 || !no_control(text) {
                return Err(IpcError::Invalid(
                    "text must be 1-24 printable characters".into(),
                ));
            }
            if tooltip
                .as_deref()
                .is_some_and(|t| chars(t) > 200 || !no_control(t))
            {
                return Err(IpcError::Invalid("tooltip too long".into()));
            }
            let _ = items; // checked by the host, which knows whether the key is new
        }
        ToHost::ItemRemove { key } => {
            if !valid_key(key) {
                return Err(IpcError::Invalid(format!("bad key {key:?}")));
            }
        }
        ToHost::ActivitySet { text } => {
            if !has(CAP_ISLAND) {
                return Err(IpcError::Invalid("island not granted".into()));
            }
            if chars(text) == 0 || chars(text) > 32 || !no_control(text) {
                return Err(IpcError::Invalid(
                    "activity must be 1-32 printable characters".into(),
                ));
            }
        }
        ToHost::ActivityClear => {}
        ToHost::Notice { text } => {
            if !has(CAP_NOTICE) {
                return Err(IpcError::Invalid("notice not granted".into()));
            }
            if chars(text) == 0 || chars(text) > 200 || !no_control(text) {
                return Err(IpcError::Invalid(
                    "notice must be 1-200 printable characters".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Pure: capabilities to grant: those requested that the user allowed.
pub fn grant(requested: &[String], allowed: &[String]) -> Vec<String> {
    requested
        .iter()
        .filter(|c| allowed.contains(c))
        .cloned()
        .collect()
}

/// Token-bucket rate limiter: `per_second` messages, with that many in burst.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    tokens: f64,
    per_second: f64,
    last: Instant,
}

impl RateLimiter {
    /// A limiter allowing `per_second` messages per second.
    pub fn new(per_second: u32) -> Self {
        Self {
            tokens: f64::from(per_second),
            per_second: f64::from(per_second),
            last: Instant::now(),
        }
    }

    /// Take one token at time `now`; false when over the limit.
    pub fn allow_at(&mut self, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + dt * self.per_second).min(self.per_second);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Take one token now.
    pub fn allow(&mut self) -> bool {
        self.allow_at(Instant::now())
    }
}

/// Supervisor backoff: delay before restart attempt `n` (0-based), or `None`
/// once a module has crashed too often and should stay off.
pub fn restart_delay(n: u32) -> Option<Duration> {
    match n {
        0 => Some(Duration::from_secs(1)),
        1 => Some(Duration::from_secs(5)),
        2 => Some(Duration::from_secs(30)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let msg = ToHost::ItemSet {
            key: "timer".into(),
            text: "25:00".into(),
            tooltip: None,
        };
        let frame = encode(7, &msg).expect("encode");
        let n = frame_len(frame[..4].try_into().expect("header")).expect("len");
        assert_eq!(n, frame.len() - 4);
        let env: Envelope<ToHost> = decode(&frame[4..]).expect("decode");
        assert_eq!(env.id, 7);
        assert_eq!(env.msg, msg);
    }

    #[test]
    fn json_shape_is_stable() {
        let env: Envelope<ToHost> = decode(
            br#"{"id":1,"type":"hello","contract":1,"name":"Timer","version":"1.0","capabilities":["bar.item"],"extra":true}"#,
        )
        .expect("unknown fields are ignored");
        assert!(matches!(env.msg, ToHost::Hello { .. }));
        let env: Envelope<ToHost> =
            decode(br#"{"type":"item.set","key":"a","text":"Hi"}"#).expect("id defaults to 0");
        assert_eq!(env.id, 0);
        assert!(
            decode::<ToHost>(br#"{"type":"format_disk"}"#).is_err(),
            "unknown type"
        );
        assert!(decode::<ToHost>(b"not json").is_err());
        let out = encode(3, &ToModule::Click { key: "a".into() }).expect("encode");
        assert_eq!(&out[4..], br#"{"id":3,"key":"a","type":"click"}"#);
    }

    #[test]
    fn oversized_frames_are_rejected() {
        assert_eq!(
            frame_len(((MAX_FRAME + 1) as u32).to_le_bytes()),
            Err(IpcError::TooLarge(MAX_FRAME + 1))
        );
        let huge = "x".repeat(MAX_FRAME);
        assert!(matches!(
            encode(1, &ToHost::Notice { text: huge }),
            Err(IpcError::TooLarge(_))
        ));
    }

    #[test]
    fn validation_enforces_limits_and_capabilities() {
        let granted = vec![CAP_BAR_ITEM.to_string()];
        let item = |key: &str, text: &str| ToHost::ItemSet {
            key: key.into(),
            text: text.into(),
            tooltip: None,
        };
        assert!(validate(&item("timer", "25:00"), &granted, 0).is_ok());
        assert!(
            validate(&item("Timer", "x"), &granted, 0).is_err(),
            "uppercase key"
        );
        assert!(
            validate(&item("timer", ""), &granted, 0).is_err(),
            "empty text"
        );
        assert!(validate(&item("timer", &"x".repeat(25)), &granted, 0).is_err());
        assert!(
            validate(&item("timer", "a\nb"), &granted, 0).is_err(),
            "control chars"
        );
        assert!(
            validate(&item("timer", "ok"), &[], 0).is_err(),
            "not granted"
        );
        let act = ToHost::ActivitySet {
            text: "Focus 18:42".into(),
        };
        assert!(validate(&act, &granted, 0).is_err(), "island not granted");
        assert!(validate(&act, &[CAP_ISLAND.into()], 0).is_ok());
        let long = ToHost::ActivitySet {
            text: "x".repeat(33),
        };
        assert!(validate(&long, &[CAP_ISLAND.into()], 0).is_err());
        let env: Envelope<ToHost> = decode(br#"{"type":"activity.clear"}"#).expect("clear");
        assert_eq!(env.msg, ToHost::ActivityClear);
        let notice = ToHost::Notice {
            text: "Done".into(),
        };
        assert!(
            validate(&notice, &granted, 0).is_err(),
            "notice not granted"
        );
        assert!(validate(&notice, &[CAP_NOTICE.into()], 0).is_ok());
    }

    #[test]
    fn only_allowed_capabilities_are_granted() {
        let req = vec!["bar.item".to_string(), "network".to_string()];
        assert_eq!(
            grant(&req, &["bar.item".into()]),
            vec!["bar.item".to_string()]
        );
        assert!(grant(&req, &[]).is_empty());
    }

    #[test]
    fn rate_limiter_allows_bursts_then_refills() {
        let t0 = Instant::now();
        let mut r = RateLimiter::new(5);
        r.last = t0;
        for _ in 0..5 {
            assert!(r.allow_at(t0));
        }
        assert!(!r.allow_at(t0), "burst used up");
        assert!(r.allow_at(t0 + Duration::from_millis(250)), "refilled");
    }

    #[test]
    fn restarts_back_off_then_give_up() {
        assert_eq!(restart_delay(0), Some(Duration::from_secs(1)));
        assert!(restart_delay(2).is_some());
        assert_eq!(restart_delay(3), None);
    }
}
