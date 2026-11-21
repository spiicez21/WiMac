//! Now-playing media for the island, through the documented WinRT
//! `GlobalSystemMediaTransportControlsSessionManager` (the same source as the
//! Windows media flyout; works with Spotify, browsers, MusicBee, …).
//!
//! A worker thread (MTA) owns the WinRT objects, subscribes to session,
//! media-property and playback changes, and publishes a [`NowPlaying`]
//! snapshot. It posts [`WM_APP_MEDIA`] to the UI thread only when the
//! snapshot changes. Album art travels as encoded image bytes so no COM
//! object crosses threads; the UI thread decodes them with WIC.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

/// Thread message: the now-playing snapshot changed.
pub const WM_APP_MEDIA: u32 = WM_APP + 15;

/// Largest album-art payload accepted (bytes).
const MAX_ART: u32 = 4 * 1024 * 1024;

/// What is playing.
#[derive(Debug, Clone, Default)]
pub struct NowPlaying {
    /// Track title.
    pub title: String,
    /// Artist (may be empty).
    pub artist: String,
    /// Currently playing (not paused/stopped).
    pub playing: bool,
    /// Encoded album art (PNG/JPEG), if the app provides it.
    pub art: Option<Vec<u8>>,
    /// AppUserModelID of the app playing it (e.g. Spotify, MSEdge, Chrome).
    pub source: String,
    /// Playback position (ms) at `captured`, and track length (ms; 0 unknown).
    pub position_ms: u64,
    /// Track length in ms (0 when the app does not report it).
    pub duration_ms: u64,
    /// When `position_ms` was measured.
    pub captured: Option<std::time::Instant>,
}

impl NowPlaying {
    /// Position now (ms): advanced locally while playing, capped at the end.
    pub fn position_now(&self) -> u64 {
        let elapsed = match (self.playing, self.captured) {
            (true, Some(at)) => at.elapsed().as_millis() as u64,
            _ => 0,
        };
        let pos = self.position_ms + elapsed;
        if self.duration_ms > 0 {
            pos.min(self.duration_ms)
        } else {
            pos
        }
    }

    /// Same track and state, ignoring the moving timeline (avoids repainting
    /// for every timeline report).
    pub fn same_content(&self, other: &Self) -> bool {
        self.title == other.title
            && self.artist == other.artist
            && self.playing == other.playing
            && self.art == other.art
            && self.source == other.source
            && self.duration_ms == other.duration_ms
    }
}

/// Pure: FILETIME-style ticks (100 ns) to milliseconds, saturating.
pub fn ticks_to_ms(ticks: i64) -> u64 {
    u64::try_from(ticks / 10_000).unwrap_or(0)
}

/// Transport commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    /// Play or pause.
    PlayPause,
    /// Next track.
    Next,
    /// Previous track.
    Previous,
}

enum Msg {
    Refresh,
    Command(MediaCommand),
    Stop,
}

/// Handle to the media worker. Dropping it stops the thread.
pub struct Media {
    tx: Sender<Msg>,
    state: Arc<Mutex<Option<NowPlaying>>>,
    worker: Option<JoinHandle<()>>,
}

impl Media {
    /// Start the worker; it posts [`WM_APP_MEDIA`] to `ui_thread` on change.
    pub fn start(ui_thread: u32) -> Self {
        let (tx, rx) = channel();
        let state = Arc::new(Mutex::new(None));
        let shared = state.clone();
        let refresh = tx.clone();
        let worker = std::thread::Builder::new()
            .name("wimac-media".into())
            .spawn(move || worker(rx, refresh, shared, ui_thread))
            .ok();
        let _ = tx.send(Msg::Refresh);
        Self { tx, state, worker }
    }

    /// Latest snapshot; `None` when no app has a media session.
    pub fn now_playing(&self) -> Option<NowPlaying> {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Send a transport command to the current session.
    pub fn command(&self, c: MediaCommand) {
        let _ = self.tx.send(Msg::Command(c));
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn read_art(reference: &IRandomAccessStreamReference) -> Option<Vec<u8>> {
    let stream = reference.OpenReadAsync().ok()?.join().ok()?;
    let size = u32::try_from(stream.Size().ok()?).ok()?;
    if size == 0 || size > MAX_ART {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size).ok()?.join().ok()?;
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(bytes)
}

/// Album art of the last track, keyed by `art_key`, so frequent playback
/// events don't re-read the thumbnail stream.
type ArtCache = Option<((String, String, String), Option<Vec<u8>>)>;

/// Pure: identifies a track for the art cache.
fn art_key(source: &str, title: &str, artist: &str) -> (String, String, String) {
    (source.into(), title.into(), artist.into())
}

fn snapshot(session: &Session, cache: &mut ArtCache) -> Option<NowPlaying> {
    let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
    if title.is_empty() {
        return None;
    }
    let playing = session
        .GetPlaybackInfo()
        .and_then(|i| i.PlaybackStatus())
        .map(|s| s == Status::Playing)
        .unwrap_or(false);
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
    let source = session
        .SourceAppUserModelId()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let key = art_key(&source, &title, &artist);
    let art = match cache {
        Some((k, art)) if *k == key => art.clone(),
        _ => {
            let art = props.Thumbnail().ok().and_then(|r| read_art(&r));
            *cache = Some((key, art.clone()));
            art
        }
    };
    Some(NowPlaying {
        title,
        artist,
        playing,
        art,
        source,
        position_ms: timeline_position(session, playing),
        duration_ms: session
            .GetTimelineProperties()
            .and_then(|t| t.EndTime())
            .map(|d| ticks_to_ms(d.Duration))
            .unwrap_or(0),
        captured: Some(std::time::Instant::now()),
    })
}

/// Current position (ms): the app's last report plus the time since, when
/// playing (apps report the timeline only occasionally).
fn timeline_position(session: &Session, playing: bool) -> u64 {
    let Ok(t) = session.GetTimelineProperties() else {
        return 0;
    };
    let pos = t.Position().map(|d| ticks_to_ms(d.Duration)).unwrap_or(0);
    if !playing {
        return pos;
    }
    let updated = t.LastUpdatedTime().map(|d| d.UniversalTime).unwrap_or(0);
    // SAFETY: no preconditions; returns the current UTC time as FILETIME.
    let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    let now = ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64;
    if updated > 0 && now > updated {
        pos + ticks_to_ms(now - updated)
    } else {
        pos
    }
}

/// Event subscriptions on one session, removed when it changes.
struct SessionWatch {
    session: Session,
    props_token: i64,
    playback_token: i64,
}

impl SessionWatch {
    fn new(session: Session, tx: &Sender<Msg>) -> Self {
        let (t1, t2) = (tx.clone(), tx.clone());
        let props_token = session
            .MediaPropertiesChanged(&TypedEventHandler::<Session, _>::new(move |_, _| {
                let _ = t1.send(Msg::Refresh);
                Ok(())
            }))
            .unwrap_or(0);
        let playback_token = session
            .PlaybackInfoChanged(&TypedEventHandler::<Session, _>::new(move |_, _| {
                let _ = t2.send(Msg::Refresh);
                Ok(())
            }))
            .unwrap_or(0);
        Self {
            session,
            props_token,
            playback_token,
        }
    }
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.props_token);
        let _ = self.session.RemovePlaybackInfoChanged(self.playback_token);
    }
}

fn worker(rx: Receiver<Msg>, tx: Sender<Msg>, state: Arc<Mutex<Option<NowPlaying>>>, ui: u32) {
    // SAFETY: this thread's own apartment, balanced by CoUninitialize below.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    let Some(manager) = Manager::RequestAsync().and_then(|op| op.join()).ok() else {
        // SAFETY: balances CoInitializeEx.
        unsafe { CoUninitialize() };
        return;
    };
    let changed_tx = tx.clone();
    let session_token = manager
        .CurrentSessionChanged(&TypedEventHandler::<
            Manager,
            windows::Media::Control::CurrentSessionChangedEventArgs,
        >::new(move |_, _| {
            let _ = changed_tx.send(Msg::Refresh);
            Ok(())
        }))
        .unwrap_or(0);
    let mut watch: Option<SessionWatch> = None;
    let mut art_cache: ArtCache = None;

    while let Ok(msg) = rx.recv() {
        let session = manager.GetCurrentSession().ok();
        match msg {
            Msg::Stop => break,
            Msg::Command(c) => {
                if let Some(s) = &session {
                    let op = match c {
                        MediaCommand::PlayPause => s.TryTogglePlayPauseAsync(),
                        MediaCommand::Next => s.TrySkipNextAsync(),
                        MediaCommand::Previous => s.TrySkipPreviousAsync(),
                    };
                    let _ = op.and_then(|o| o.join());
                }
            }
            Msg::Refresh => {}
        }
        // Re-subscribe when the current session changes.
        let same = match (&watch, &session) {
            (Some(w), Some(s)) => w.session == *s,
            (None, None) => true,
            _ => false,
        };
        if !same {
            watch = session.clone().map(|s| SessionWatch::new(s, &tx));
        }
        let snap = session.as_ref().and_then(|s| snapshot(s, &mut art_cache));
        let changed = {
            let mut cur = state.lock().unwrap_or_else(|p| p.into_inner());
            let changed = match (&*cur, &snap) {
                (Some(a), Some(b)) => !a.same_content(b),
                (None, None) => false,
                _ => true,
            };
            *cur = snap;
            changed
        };
        if changed {
            // SAFETY: plain message to the UI thread.
            let _ = unsafe { PostThreadMessageW(ui, WM_APP_MEDIA, WPARAM(0), LPARAM(0)) };
        }
    }
    drop(watch);
    let _ = manager.RemoveCurrentSessionChanged(session_token);
    drop(manager);
    // SAFETY: balances CoInitializeEx; all WinRT objects are dropped.
    unsafe { CoUninitialize() };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_convert_and_saturate() {
        assert_eq!(ticks_to_ms(10_000), 1);
        assert_eq!(ticks_to_ms(1_800_000_000), 180_000);
        assert_eq!(ticks_to_ms(-5), 0);
    }

    #[test]
    fn position_advances_only_while_playing_and_caps() {
        let at = std::time::Instant::now() - std::time::Duration::from_secs(2);
        let mut n = NowPlaying {
            position_ms: 1000,
            duration_ms: 2500,
            captured: Some(at),
            playing: true,
            ..Default::default()
        };
        assert_eq!(n.position_now(), 2500, "capped at the end");
        n.duration_ms = 10_000;
        assert!(n.position_now() >= 3000);
        n.playing = false;
        assert_eq!(n.position_now(), 1000);
    }

    #[test]
    fn timeline_changes_alone_are_not_content_changes() {
        let a = NowPlaying {
            title: "x".into(),
            position_ms: 1,
            ..Default::default()
        };
        let b = NowPlaying {
            position_ms: 999,
            ..a.clone()
        };
        assert!(a.same_content(&b));
    }
}

#[cfg(test)]
mod live {
    #[test]
    #[ignore = "diagnostic: prints the current media session"]
    fn print_now_playing() {
        let m = super::Media::start(0);
        std::thread::sleep(std::time::Duration::from_secs(3));
        match m.now_playing() {
            Some(n) => eprintln!(
                "NOW title={:?} artist={:?} playing={} art_bytes={}",
                n.title,
                n.artist,
                n.playing,
                n.art.as_ref().map(|a| a.len()).unwrap_or(0)
            ),
            None => eprintln!("NOW none"),
        }
    }
}

#[cfg(test)]
mod live_sessions {
    #[test]
    #[ignore = "diagnostic: lists media sessions Windows knows about"]
    fn print_sessions() {
        use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as M;
        match M::RequestAsync().and_then(|op| op.join()) {
            Err(e) => eprintln!("SESS request failed: {e}"),
            Ok(m) => {
                let sessions = m.GetSessions().map(|v| v.Size().unwrap_or(0));
                eprintln!("SESS count={sessions:?}");
                if let Ok(list) = m.GetSessions() {
                    for s in list {
                        eprintln!(
                            "SESS app={:?}",
                            s.SourceAppUserModelId().map(|h| h.to_string())
                        );
                    }
                }
            }
        }
    }
}
