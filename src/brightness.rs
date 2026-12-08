//! Monitor brightness over DDC/CI (VCP code 0x10) for the monitor under the mouse cursor.
//!
//! All DDC/CI traffic happens on one worker thread, started on first use. Requests that
//! pile up while a (slow, ~50 ms) DDC write is in flight are merged into one write, so
//! holding the key down stays smooth.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, SetVCPFeature,
    PHYSICAL_MONITOR,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, HMONITOR, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW};

use crate::state::{shared, WM_APP_BRIGHTNESS};

const VCP_BRIGHTNESS: u8 = 0x10;
/// wparam value of WM_APP_BRIGHTNESS meaning "this monitor does not answer DDC/CI".
pub const UNSUPPORTED: usize = usize::MAX;
/// Re-read the monitor's value after this much idle time (it may have been changed
/// with the monitor's own buttons).
const STALE: Duration = Duration::from_secs(10);

enum Req {
    Nudge(isize, i32),
    Invalidate,
}

static TX: OnceLock<Mutex<Sender<Req>>> = OnceLock::new();

fn sender() -> &'static Mutex<Sender<Req>> {
    TX.get_or_init(|| {
        let (tx, rx) = channel();
        std::thread::spawn(move || worker(rx));
        Mutex::new(tx)
    })
}

/// Change the brightness of the monitor under the cursor by `delta` percent.
pub fn nudge(delta: i32) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let _ = sender().lock().unwrap().send(Req::Nudge(hmon.0 as isize, delta));
    }
}

/// Monitors were added/removed/rearranged: drop cached handles.
pub fn invalidate() {
    if let Some(tx) = TX.get() {
        let _ = tx.lock().unwrap().send(Req::Invalidate);
    }
}

struct Mon {
    phys: Vec<PHYSICAL_MONITOR>,
    cur: u32,
    max: u32,
    used: Instant,
}

impl Drop for Mon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyPhysicalMonitors(&self.phys);
        }
    }
}

fn read(phys: &[PHYSICAL_MONITOR]) -> Option<(u32, u32)> {
    for _ in 0..3 {
        for p in phys {
            let (mut cur, mut max) = (0u32, 0u32);
            let ok = unsafe {
                GetVCPFeatureAndVCPFeatureReply(p.hPhysicalMonitor, VCP_BRIGHTNESS, None, &mut cur, Some(&mut max))
            };
            if ok != 0 && max > 0 {
                return Some((cur.min(max), max));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

fn open(hmon: isize) -> Option<Mon> {
    let hm = HMONITOR(hmon as *mut c_void);
    let mut n = 0u32;
    unsafe {
        GetNumberOfPhysicalMonitorsFromHMONITOR(hm, &mut n).ok()?;
        if n == 0 {
            return None;
        }
        let mut phys = vec![PHYSICAL_MONITOR::default(); n as usize];
        GetPhysicalMonitorsFromHMONITOR(hm, &mut phys).ok()?;
        let Some((cur, max)) = read(&phys) else {
            let _ = DestroyPhysicalMonitors(&phys);
            return None;
        };
        Some(Mon { phys, cur, max, used: Instant::now() })
    }
}

fn write(m: &Mon, v: u32) -> bool {
    let mut any = false;
    for p in &m.phys {
        any |= unsafe { SetVCPFeature(p.hPhysicalMonitor, VCP_BRIGHTNESS, v) } != 0;
    }
    any
}

fn post(pct: usize, hmon: isize) {
    let h = shared().hwnd.load(std::sync::atomic::Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut c_void), WM_APP_BRIGHTNESS, WPARAM(pct), LPARAM(hmon));
        }
    }
}

fn pct_of(v: u32, max: u32) -> i32 {
    ((v as f64 * 100.0 / max as f64).round()) as i32
}

/// New percentage after moving `delta` from `pct`, snapped to the `step` grid.
fn target(pct: i32, delta: i32, step: i32) -> i32 {
    let step = step.max(1);
    let raw = (pct + delta) as f64 / step as f64;
    ((raw.round() as i32) * step).clamp(0, 100)
}

fn apply(cache: &mut HashMap<isize, Mon>, hmon: isize, delta: i32, step: i32) {
    for attempt in 0..2 {
        if !cache.contains_key(&hmon) {
            match open(hmon) {
                Some(m) => {
                    cache.insert(hmon, m);
                }
                None => {
                    crate::util::log("brightness: monitor does not answer DDC/CI");
                    post(UNSUPPORTED, hmon);
                    return;
                }
            }
        }
        let m = cache.get_mut(&hmon).unwrap();
        if m.used.elapsed() > STALE {
            if let Some((cur, max)) = read(&m.phys) {
                m.cur = cur;
                m.max = max;
            }
        }
        m.used = Instant::now();
        let pct = target(pct_of(m.cur, m.max), delta, step);
        let v = ((pct as f64 * m.max as f64 / 100.0).round() as u32).min(m.max);
        if v == m.cur {
            post(pct as usize, hmon);
            return;
        }
        if write(m, v) {
            m.cur = v;
            post(pct as usize, hmon);
            // Many monitors drop commands that arrive less than ~50 ms apart.
            std::thread::sleep(Duration::from_millis(40));
            return;
        }
        // Stale handle (monitor slept / reconnected): reopen and retry once.
        cache.remove(&hmon);
        if attempt == 1 {
            crate::util::log("brightness: DDC/CI write failed");
            post(UNSUPPORTED, hmon);
        }
    }
}

fn worker(rx: Receiver<Req>) {
    let step = shared().config.brightness_step.clamp(1, 100) as i32;
    let mut cache: HashMap<isize, Mon> = HashMap::new();
    while let Ok(first) = rx.recv() {
        // Merge everything that queued up while we were busy.
        let mut pending: Vec<(isize, i32)> = Vec::new();
        let mut take = |r: Req, cache: &mut HashMap<isize, Mon>| match r {
            Req::Invalidate => cache.clear(),
            Req::Nudge(h, d) => match pending.iter_mut().find(|(ph, _)| *ph == h) {
                Some((_, pd)) => *pd += d,
                None => pending.push((h, d)),
            },
        };
        take(first, &mut cache);
        while let Ok(r) = rx.try_recv() {
            take(r, &mut cache);
        }
        for (h, d) in pending {
            if d != 0 {
                apply(&mut cache, h, d, step);
            }
        }
    }
}
