//! Firefox hotkey: bring Firefox to the monitor under the mouse.
//!
//! If a Firefox window is open on this virtual desktop, it is moved here (unless one is here
//! already) and brought to the front. Otherwise a new window is opened; Firefox puts new windows
//! where it last closed one, so we move it once it appears. Nothing runs until the hotkey is
//! pressed. While waiting, the main window listens for shell "window created" messages (no
//! polling) and stops at the first Firefox window, or after `WAIT_MS`.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, DeregisterShellHookWindow, EnumWindows,
    GetClassNameW, GetCursorPos, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, KillTimer,
    RegisterShellHookWindow, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowPlacement, SetWindowPos, ShowWindow, ASFW_ANY, GWL_EXSTYLE, GW_OWNER,
    HSHELL_WINDOWCREATED, MSGFLT_ALLOW, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE, SW_RESTORE,
    SW_SHOWNORMAL, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW,
};

use crate::state::shared;
use crate::util::log;

/// Timer id on the main window that ends the wait for a new window.
pub const TIMER: usize = 0xF1F0;
/// How long to wait for Firefox to show its window (a cold start can take a few seconds).
const WAIT_MS: u32 = 15_000;
/// Segoe Fluent Icons "Globe" glyph, for the "not found" overlay.
const GLYPH: &str = "\u{E774}";

/// The registered "SHELLHOOK" message (0 until a new window is first opened).
static SHELL_MSG: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// Monitor to put the next Firefox window on, while we are waiting for it.
    static TARGET: Cell<Option<isize>> = const { Cell::new(None) };
}

pub fn shell_msg() -> u32 {
    SHELL_MSG.load(Ordering::Relaxed)
}

/// `firefox_path` from config, else "firefox.exe" (Windows finds it through App Paths).
fn exe() -> String {
    let p = crate::util::expand_env(&shared().config.firefox_path);
    if p.trim().is_empty() { "firefox.exe".into() } else { p }
}

fn exe_name() -> String {
    let p = exe();
    p.rsplit(['\\', '/']).next().unwrap_or(&p).to_ascii_lowercase()
}

/// Hotkey pressed: bring an open Firefox window here, or open a new one.
pub fn open(hwnd: HWND) {
    let mon = unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
    };

    if let Some(win) = find_open(mon) {
        stop(hwnd);
        unsafe {
            move_to(win, mon);
            let _ = SetForegroundWindow(win);
        }
        return;
    }

    TARGET.with(|t| t.set(Some(mon.0 as isize)));
    unsafe {
        if shell_msg() == 0 {
            let m = RegisterWindowMessageW(w!("SHELLHOOK"));
            // We may run elevated; the notifications come from the normal-user side.
            let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
            SHELL_MSG.store(m, Ordering::Relaxed);
        }
        let _ = RegisterShellHookWindow(hwnd);
        SetTimer(hwnd, TIMER, WAIT_MS, None);

        // We just received the hotkey, so we may hand foreground rights on to Firefox.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if !crate::shell::exec(&exe(), "-new-window") {
        stop(hwnd);
        crate::osd::show_text(GLYPH, "Firefox was not found. Set firefox_path in the settings.");
    }
}

/// Stop waiting (window found, or timed out).
pub fn stop(hwnd: HWND) {
    TARGET.with(|t| t.set(None));
    unsafe {
        let _ = DeregisterShellHookWindow(hwnd);
        let _ = KillTimer(hwnd, TIMER);
    }
}

/// A shell hook message arrived on the main window.
pub fn on_shell(hwnd: HWND, wp: WPARAM, lp: LPARAM) {
    if (wp.0 as u32 & 0x7FFF) != HSHELL_WINDOWCREATED {
        return;
    }
    let Some(mon) = TARGET.with(|t| t.get()) else {
        stop(hwnd);
        return;
    };
    let win = HWND(lp.0 as *mut c_void);
    if !is_firefox_window(win) {
        return;
    }
    stop(hwnd);
    unsafe {
        move_to(win, HMONITOR(mon as *mut c_void));
        let _ = SetForegroundWindow(win);
    }
}

/// The Firefox window to bring to `mon`: the most recently used one already on `mon`, else the
/// most recently used one anywhere. Windows on other virtual desktops are ignored.
fn find_open(mon: HMONITOR) -> Option<HWND> {
    unsafe extern "system" fn cb(win: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<HWND>);
        if IsWindowVisible(win).as_bool() && !is_cloaked(win) && is_firefox_window(win) {
            out.push(win);
        }
        TRUE
    }
    // EnumWindows goes from the top of the Z-order down, i.e. most recently used first.
    let mut wins: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut wins as *mut Vec<HWND> as isize));
    }
    let here = wins.iter().copied().find(|&w| unsafe { monitor_of(w) } == mon);
    here.or_else(|| wins.first().copied())
}

/// True for windows on another virtual desktop (and other windows DWM hides).
fn is_cloaked(win: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(win, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok()
            && cloaked != 0
    }
}

fn is_firefox_window(win: HWND) -> bool {
    unsafe {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(win, &mut cls) as usize;
        if String::from_utf16_lossy(&cls[..n]) != "MozillaWindowClass" {
            return false;
        }
        if GetWindow(win, GW_OWNER).is_ok_and(|o| !o.is_invalid())
            || GetWindowLongPtrW(win, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
        {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(win, Some(&mut pid));
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let path = crate::gameboost::image_path(h);
        let _ = CloseHandle(h);
        path.is_some_and(|p| p.to_ascii_lowercase().ends_with(&format!("\\{}", exe_name())))
    }
}

fn work_area(mon: HMONITOR) -> Option<RECT> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(mon, &mut mi).as_bool().then_some(mi.rcWork) }
}

/// Offset between workspace coordinates (used by WINDOWPLACEMENT) and screen coordinates:
/// the top-left of the primary monitor's work area.
fn workspace_origin() -> (i32, i32) {
    let primary = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    work_area(primary).map(|r| (r.left, r.top)).unwrap_or((0, 0))
}

fn offset(r: RECT, (dx, dy): (i32, i32)) -> RECT {
    RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy }
}

fn placement(win: HWND) -> Option<WINDOWPLACEMENT> {
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(win, &mut wp).ok().map(|_| wp) }
}

/// The monitor a window is on; for a minimized window, the one it will be restored to.
unsafe fn monitor_of(win: HWND) -> HMONITOR {
    if IsIconic(win).as_bool() {
        if let Some(wp) = placement(win) {
            let (x, y) = workspace_origin();
            return MonitorFromRect(&offset(wp.rcNormalPosition, (x, y)), MONITOR_DEFAULTTONEAREST);
        }
    }
    MonitorFromWindow(win, MONITOR_DEFAULTTONEAREST)
}

/// Centre `w`×`h` in `wa`, shrinking it to fit.
fn centred(wa: &RECT, w: i32, h: i32) -> RECT {
    let (ww, wh) = (wa.right - wa.left, wa.bottom - wa.top);
    let (w, h) = (w.min(ww), h.min(wh));
    let (x, y) = (wa.left + (ww - w) / 2, wa.top + (wh - h) / 2);
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// Move a top-level window to monitor `mon` (restoring it if minimized), keeping it maximized
/// if it was.
unsafe fn move_to(win: HWND, mon: HMONITOR) {
    let iconic = IsIconic(win).as_bool();
    if monitor_of(win) == mon {
        if iconic {
            let _ = ShowWindow(win, SW_RESTORE);
        }
        return;
    }
    let Some(wa) = work_area(mon) else { return };
    let Some(mut wp) = placement(win) else {
        log("firefox: GetWindowPlacement failed");
        return;
    };
    let maximized =
        IsZoomed(win).as_bool() || (iconic && wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0);

    let (ox, oy) = workspace_origin();
    let n = wp.rcNormalPosition;
    wp.rcNormalPosition = offset(centred(&wa, n.right - n.left, n.bottom - n.top), (-ox, -oy));
    wp.showCmd = SW_SHOWNORMAL.0 as u32;
    if SetWindowPlacement(win, &wp).is_err() {
        log("firefox: SetWindowPlacement failed");
        return;
    }

    if maximized {
        let _ = ShowWindow(win, SW_MAXIMIZE);
    } else {
        // Moving to a monitor with another scale makes Firefox resize itself: centre it again.
        let mut cur = RECT::default();
        if GetWindowRect(win, &mut cur).is_ok() {
            let c = centred(&wa, cur.right - cur.left, cur.bottom - cur.top);
            let _ = SetWindowPos(
                win,
                HWND::default(),
                c.left,
                c.top,
                c.right - c.left,
                c.bottom - c.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}
