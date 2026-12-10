//! Runs the modules listed in `config.toml` (ADR-016, as amended: the bar
//! hosts modules because it draws their items; the core supervises the bar).
//!
//! Per enabled module, one supervisor thread:
//! 1. creates the module's pipe (current user only, local only, one instance);
//! 2. starts the executable with `--wimac-pipe <name>` and no console;
//! 3. accepts the connection only from that process (PID check);
//! 4. reads `hello`, grants the requested capabilities the user allowed in
//!    the config, and replies `welcome`;
//! 5. validates and rate-limits every message, applies bar items and
//!    notices, and tells the UI thread to redraw;
//! 6. restarts a crashed module with backoff (1 s, 5 s, 30 s), then leaves it
//!    off with a notice.
//!
//! Nothing runs unless the user lists a module with `enabled = true`, and the
//! bar never runs in safe mode, so neither do modules.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wimac_config::ModuleConfig;
use wimac_ipc::pipe::{Pipe, pipe_name};
use wimac_ipc::{
    CONTRACT, IpcError, MAX_ITEMS, PIPE_ARG, RateLimiter, ToHost, ToModule, grant, restart_delay,
    valid_key, validate,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

/// Thread message: module items or notices changed.
pub const WM_APP_MODULE: u32 = WM_APP + 24;
/// Thread message: bar item `wParam` (index into [`items`]) was clicked.
pub const WM_APP_MODULE_CLICK: u32 = WM_APP + 25;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Messages per second a module may send.
const RATE: u32 = 100;
/// A module that ran this long has its crash count reset.
const STABLE: Duration = Duration::from_secs(60);

/// A bar item from a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Module id.
    pub module: String,
    /// Item key within the module.
    pub key: String,
    /// Text in the bar.
    pub text: String,
    /// Tooltip / accessible description.
    pub tooltip: Option<String>,
}

#[derive(Default)]
struct Shared {
    items: Vec<Item>,
    notices: VecDeque<String>,
    /// The latest live activity: (module id, text).
    activity: Option<(String, String)>,
}

/// Pure: apply a validated message to the item list; returns a notice text
/// for `Notice`. New keys beyond [`MAX_ITEMS`] per module are refused.
fn apply(items: &mut Vec<Item>, module: &str, msg: ToHost) -> Result<Option<String>, IpcError> {
    match msg {
        ToHost::ItemSet { key, text, tooltip } => {
            if let Some(it) = items
                .iter_mut()
                .find(|i| i.module == module && i.key == key)
            {
                it.text = text;
                it.tooltip = tooltip;
            } else if items.iter().filter(|i| i.module == module).count() >= MAX_ITEMS {
                return Err(IpcError::Invalid(format!("at most {MAX_ITEMS} bar items")));
            } else {
                items.push(Item {
                    module: module.into(),
                    key,
                    text,
                    tooltip,
                });
            }
            Ok(None)
        }
        ToHost::ItemRemove { key } => {
            items.retain(|i| !(i.module == module && i.key == key));
            Ok(None)
        }
        ToHost::Notice { text } => Ok(Some(text)),
        // Live activities are kept by the host (see `serve`).
        ToHost::ActivitySet { .. } | ToHost::ActivityClear => Ok(None),
        ToHost::Hello { .. } => Err(IpcError::Invalid("hello already received".into())),
    }
}

/// Pure: is this module entry runnable? Returns why not.
pub fn check_config(m: &ModuleConfig) -> Result<(), String> {
    if !valid_key(&m.id) {
        return Err(format!(
            "module id {:?} must be lowercase letters, digits, - or _",
            m.id
        ));
    }
    let p = std::path::Path::new(&m.path);
    if !p.is_absolute() || p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("exe")) {
        return Err(format!(
            "module {}: path must be a full path to an .exe",
            m.id
        ));
    }
    Ok(())
}

struct Running {
    pipe: Arc<Mutex<Option<Arc<Pipe>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// All running modules. Dropping it stops them.
pub struct ModuleHost {
    shared: Arc<Mutex<Shared>>,
    modules: Vec<(String, Running)>,
}

fn post(ui: u32, msg: u32, w: usize) {
    // SAFETY: plain message to the UI thread.
    let _ = unsafe { PostThreadMessageW(ui, msg, WPARAM(w), LPARAM(0)) };
}

impl ModuleHost {
    /// Start every enabled module in `configs`.
    pub fn start(configs: &[ModuleConfig], instance: &str, ui: u32) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let mut modules = Vec::new();
        for m in configs.iter().filter(|m| m.enabled) {
            if let Err(e) = check_config(m) {
                eprintln!("wimac-bar: {e}");
                continue;
            }
            let pipe = Arc::new(Mutex::new(None));
            let stop = Arc::new(AtomicBool::new(false));
            let (cfg, name) = (m.clone(), pipe_name(instance, &m.id));
            let (sh, p, st) = (shared.clone(), pipe.clone(), stop.clone());
            let thread = std::thread::Builder::new()
                .name(format!("wimac-module-{}", m.id))
                .spawn(move || supervise(cfg, name, sh, p, st, ui))
                .ok();
            modules.push((m.id.clone(), Running { pipe, stop, thread }));
        }
        Self { shared, modules }
    }

    /// Current bar items, in a stable order.
    pub fn items(&self) -> Vec<Item> {
        self.shared
            .lock()
            .map(|s| s.items.clone())
            .unwrap_or_default()
    }

    /// The live activity to show in the island, if any module set one.
    pub fn activity(&self) -> Option<String> {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.activity.as_ref().map(|(_, t)| t.clone()))
    }

    /// Notices received since the last call.
    pub fn take_notices(&self) -> Vec<String> {
        self.shared
            .lock()
            .map(|mut s| s.notices.drain(..).collect())
            .unwrap_or_default()
    }

    /// Forward a click on item `index` (from [`items`]) to its module.
    pub fn click(&self, index: usize) {
        let Some(item) = self.items().get(index).cloned() else {
            return;
        };
        if let Some((_, r)) = self.modules.iter().find(|(id, _)| *id == item.module)
            && let Some(p) = r.pipe.lock().ok().and_then(|p| p.clone())
        {
            let _ = p.send(0, &ToModule::Click { key: item.key });
        }
    }
}

impl Drop for ModuleHost {
    fn drop(&mut self) {
        for (_, r) in &self.modules {
            r.stop.store(true, Ordering::SeqCst);
            if let Some(p) = r.pipe.lock().ok().and_then(|p| p.clone()) {
                let _ = p.send(0, &ToModule::Shutdown);
            }
        }
        // Well-behaved modules exit on `shutdown`; after 3 s, unblock the
        // readers of any that didn't (their processes are then ended).
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline
            && self
                .modules
                .iter()
                .any(|(_, r)| r.thread.as_ref().is_some_and(|t| !t.is_finished()))
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        for (_, r) in &self.modules {
            if let Some(p) = r.pipe.lock().ok().and_then(|p| p.clone()) {
                p.cancel();
            }
        }
        for (_, r) in &mut self.modules {
            if let Some(t) = r.thread.take() {
                let _ = t.join();
            }
        }
    }
}

fn supervise(
    cfg: ModuleConfig,
    name: String,
    shared: Arc<Mutex<Shared>>,
    slot: Arc<Mutex<Option<Arc<Pipe>>>>,
    stop: Arc<AtomicBool>,
    ui: u32,
) {
    let mut attempt = 0u32;
    loop {
        let started = Instant::now();
        let result = run_once(&cfg, &name, &shared, &slot, &stop, ui);
        // Its items go away with it.
        if let Ok(mut s) = shared.lock() {
            s.items.retain(|i| i.module != cfg.id);
            if s.activity.as_ref().is_some_and(|(m, _)| *m == cfg.id) {
                s.activity = None;
            }
        }
        post(ui, WM_APP_MODULE, 0);
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if let Err(e) = &result {
            eprintln!("wimac-bar: module {}: {e}", cfg.id);
        }
        if started.elapsed() >= STABLE {
            attempt = 0;
        }
        let Some(delay) = restart_delay(attempt) else {
            if let Ok(mut s) = shared.lock() {
                s.notices.push_back(format!(
                    "Module {} keeps stopping; it was turned off.",
                    cfg.id
                ));
            }
            post(ui, WM_APP_MODULE, 0);
            return;
        };
        attempt += 1;
        let until = Instant::now() + delay;
        while Instant::now() < until {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn run_once(
    cfg: &ModuleConfig,
    name: &str,
    shared: &Arc<Mutex<Shared>>,
    slot: &Arc<Mutex<Option<Arc<Pipe>>>>,
    stop: &Arc<AtomicBool>,
    ui: u32,
) -> Result<(), String> {
    let pipe = Arc::new(Pipe::server(name).map_err(|e| e.to_string())?);
    let mut child = Command::new(&cfg.path)
        .arg(PIPE_ARG)
        .arg(name)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("couldn't start {}: {e}", cfg.path))?;
    let result = serve(cfg, &pipe, &mut child, shared, slot, stop, ui);
    *slot.lock().map_err(|_| "poisoned")? = None;
    // Give a stopping module 3 s to exit on its own, then end it.
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return result;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn serve(
    cfg: &ModuleConfig,
    pipe: &Arc<Pipe>,
    child: &mut Child,
    shared: &Arc<Mutex<Shared>>,
    slot: &Arc<Mutex<Option<Arc<Pipe>>>>,
    stop: &Arc<AtomicBool>,
    ui: u32,
) -> Result<(), String> {
    let pid = pipe
        .accept(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    if pid != child.id() {
        return Err(format!("unexpected client process {pid}"));
    }
    let hello = pipe.read::<ToHost>().map_err(|e| e.to_string())?;
    let ToHost::Hello {
        contract,
        capabilities,
        ..
    } = &hello.msg
    else {
        return Err("first message must be hello".into());
    };
    validate(&hello.msg, &[], 0).map_err(|e| e.to_string())?;
    if *contract != CONTRACT {
        let _ = pipe.send(
            hello.id,
            &ToModule::Error {
                message: format!("WiMac speaks contract {CONTRACT}"),
            },
        );
        return Err(format!("unsupported contract {contract}"));
    }
    let granted = grant(capabilities, &cfg.capabilities);
    pipe.send(
        hello.id,
        &ToModule::Welcome {
            contract: CONTRACT,
            granted: granted.clone(),
        },
    )
    .map_err(|e| e.to_string())?;
    *slot.lock().map_err(|_| "poisoned")? = Some(pipe.clone());
    let mut limiter = RateLimiter::new(RATE);
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let env = match pipe.read::<ToHost>() {
            Ok(env) => env,
            Err(IpcError::Io(_)) => return Ok(()), // module exited or pipe closed
            Err(e) => {
                let _ = pipe.send(
                    0,
                    &ToModule::Error {
                        message: e.to_string(),
                    },
                );
                continue;
            }
        };
        if !limiter.allow() {
            continue; // over the limit: dropped
        }
        let count = shared
            .lock()
            .map(|s| s.items.iter().filter(|i| i.module == cfg.id).count())
            .unwrap_or(0);
        let outcome = validate(&env.msg, &granted, count).and_then(|_| {
            let mut s = shared.lock().map_err(|_| IpcError::Io("poisoned".into()))?;
            match &env.msg {
                ToHost::ActivitySet { text } => s.activity = Some((cfg.id.clone(), text.clone())),
                ToHost::ActivityClear => {
                    if s.activity.as_ref().is_some_and(|(m, _)| *m == cfg.id) {
                        s.activity = None;
                    }
                }
                _ => {}
            }
            let notice = apply(&mut s.items, &cfg.id, env.msg)?;
            if let Some(n) = notice {
                s.notices.push_back(n);
            }
            Ok(())
        });
        match outcome {
            Ok(()) => post(ui, WM_APP_MODULE, 0),
            Err(e) => {
                let _ = pipe.send(
                    env.id,
                    &ToModule::Error {
                        message: e.to_string(),
                    },
                );
            }
        }
    }
}

thread_local! {
    /// Items as last drawn (UI thread), for the bar's layout.
    static ITEMS: RefCell<Vec<Item>> = const { RefCell::new(Vec::new()) };
}

/// Store the items the bar should draw (UI thread).
pub fn set_items(items: Vec<Item>) {
    ITEMS.with(|i| *i.borrow_mut() = items);
}

/// Items to draw (UI thread).
pub fn items() -> Vec<Item> {
    ITEMS.with(|i| i.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(key: &str, text: &str) -> ToHost {
        ToHost::ItemSet {
            key: key.into(),
            text: text.into(),
            tooltip: None,
        }
    }

    #[test]
    fn items_are_set_updated_removed_and_capped() {
        let mut items = Vec::new();
        apply(&mut items, "a", set("x", "1")).expect("add");
        apply(&mut items, "a", set("x", "2")).expect("update");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "2");
        apply(&mut items, "b", set("x", "other module")).expect("same key, other module");
        for k in ["y", "z"] {
            apply(&mut items, "a", set(k, "t")).expect("within limit");
        }
        assert!(
            apply(&mut items, "a", set("w", "t")).is_err(),
            "4th item refused"
        );
        apply(&mut items, "a", ToHost::ItemRemove { key: "x".into() }).expect("remove");
        assert_eq!(items.iter().filter(|i| i.module == "a").count(), 2);
        assert_eq!(
            apply(&mut items, "a", ToHost::Notice { text: "hi".into() }).expect("notice"),
            Some("hi".into())
        );
    }

    #[test]
    fn config_entries_are_checked() {
        let m = |id: &str, path: &str| ModuleConfig {
            id: id.into(),
            path: path.into(),
            enabled: true,
            capabilities: vec![],
        };
        assert!(check_config(&m("pomodoro", r"C:\m\p.exe")).is_ok());
        assert!(check_config(&m("Bad Id", r"C:\m\p.exe")).is_err());
        assert!(check_config(&m("p", "p.exe")).is_err(), "relative path");
        assert!(
            check_config(&m("p", r"C:\m\script.ps1")).is_err(),
            "not an exe"
        );
    }
}
