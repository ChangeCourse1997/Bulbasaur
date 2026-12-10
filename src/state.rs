//! Process-wide shared state (index, apps, history, query generation).

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU64};
use std::sync::mpsc::Sender;
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::Config;
use crate::index::Index;
use crate::rank::History;
use crate::search::Hit;

pub const WM_APP_TOGGLE: u32 = WM_APP + 1;
pub const WM_APP_RESULTS: u32 = WM_APP + 2;
pub const WM_APP_STATUS: u32 = WM_APP + 3;
pub const WM_APP_TRAY: u32 = WM_APP + 4;
pub const WM_APP_REFRESH: u32 = WM_APP + 5; // index or app list changed: re-run query
pub const WM_APP_HIDE: u32 = WM_APP + 6;
pub const WM_APP_QUIT: u32 = WM_APP + 7;
pub const WM_APP_BRIGHTNESS: u32 = WM_APP + 8; // wparam: percent or brightness::UNSUPPORTED, lparam: HMONITOR
pub const WM_APP_BOOST: u32 = WM_APP + 9; // game boost finished: show gameboost::take_result()

#[derive(Clone)]
pub struct AppEntry {
    pub name: String,
    pub lower: String,
    pub id: String,
}

#[derive(Default)]
pub struct Apps {
    pub list: Vec<AppEntry>,
    pub names: HashSet<String>,
    pub loaded: Option<Instant>,
}

pub struct Shared {
    pub config: Config,
    pub elevated: bool,
    pub index: RwLock<Index>,
    pub apps: RwLock<Apps>,
    pub history: Mutex<History>,
    pub gen: AtomicU64,
    pub results: Mutex<Option<(u64, Vec<Hit>)>>,
    pub hwnd: AtomicIsize,
    pub status: Mutex<String>,
    pub indexing: std::sync::atomic::AtomicBool,
    rescan: Mutex<bool>,
    rescan_cv: Condvar,
    pub query_tx: Mutex<Sender<(u64, String)>>,
    /// (index generation, scope path -> entry index)
    pub scope_cache: Mutex<(u64, HashMap<String, u32>)>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

pub fn init(config: Config, elevated: bool, history: History, tx: Sender<(u64, String)>) {
    let s = Shared {
        config,
        elevated,
        index: RwLock::new(Index::new()),
        apps: RwLock::new(Apps::default()),
        history: Mutex::new(history),
        gen: AtomicU64::new(0),
        results: Mutex::new(None),
        hwnd: AtomicIsize::new(0),
        status: Mutex::new("Starting…".into()),
        indexing: std::sync::atomic::AtomicBool::new(true),
        rescan: Mutex::new(false),
        rescan_cv: Condvar::new(),
        query_tx: Mutex::new(tx),
        scope_cache: Mutex::new((u64::MAX, HashMap::new())),
    };
    let _ = SHARED.set(s);
}

pub fn shared() -> &'static Shared {
    SHARED.get().expect("state not initialised")
}

impl Shared {
    pub fn post(&self, msg: u32) {
        let h = self.hwnd.load(std::sync::atomic::Ordering::Relaxed);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(HWND(h as *mut c_void), msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn set_status(&self, s: String) {
        crate::util::log(&s);
        *self.status.lock().unwrap() = s;
        self.post(WM_APP_STATUS);
    }

    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    pub fn request_rescan(&self) {
        *self.rescan.lock().unwrap() = true;
        self.rescan_cv.notify_all();
    }

    pub fn take_rescan(&self) -> bool {
        std::mem::take(&mut *self.rescan.lock().unwrap())
    }

    /// Sleep up to `dur`, waking early if a rescan is requested.
    pub fn wait_rescan(&self, dur: Duration) {
        let g = self.rescan.lock().unwrap();
        let (mut g, _) = self.rescan_cv.wait_timeout_while(g, dur, |r| !*r).unwrap();
        *g = false;
    }

    /// Replace the whole index (after a full build).
    pub fn swap_index(&self, mut idx: Index) {
        let mut w = self.index.write().unwrap();
        idx.gen = w.gen.max(idx.gen) + 1;
        *w = idx;
        drop(w);
        self.post(WM_APP_REFRESH);
    }
}
