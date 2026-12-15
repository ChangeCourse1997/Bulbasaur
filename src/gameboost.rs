//! Game boost: close background apps that use a lot of memory, free the standby list, and bring
//! the closed apps back afterwards ("End game boost").
//!
//! Nothing here runs until the command is used. Closing runs on a short-lived thread that exits
//! when it is done (about 3 s).

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{s, w, PCSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, LRESULT, TRUE,
    WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, GetStockObject, SetBkColor, SetTextColor, HBRUSH, HDC,
    WHITE_BRUSH,
};
use windows::Win32::Security::SE_PROF_SINGLE_PROCESS_NAME;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::ProcessStatus::{EnumProcesses, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Controls::BST_CHECKED;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows,
    GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    ShowWindow, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, BM_GETCHECK, BM_SETCHECK,
    CW_USEDEFAULT, GW_OWNER, GWL_USERDATA, HMENU, MSG, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORSTATIC, WM_DESTROY,
    WM_SETFONT, WNDCLASSW,
    WS_CAPTION, WS_CHILD, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::state::{shared, WM_APP_BOOST};
use crate::ui;
use crate::util::{data_dir, log, wide, pcwstr};

/// Segoe Fluent Icons "Game" glyph.
pub const GLYPH: &str = "\u{E7FC}";
/// How long apps get to close after WM_CLOSE before leftovers are ended.
const CLOSE_WAIT: Duration = Duration::from_secs(3);
const MB: usize = 1024 * 1024;

static RUNNING: AtomicBool = AtomicBool::new(false);
static RESULT: Mutex<Option<String>> = Mutex::new(None);
/// PID of the window that was foreground before Bulbasaur took focus.
static PREV_FG: AtomicU32 = AtomicU32::new(0);

pub fn set_prev_foreground(pid: u32) {
    PREV_FG.store(pid, Ordering::Relaxed);
}

#[link(name = "kernel32")]
extern "system" {
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> BOOL;
}

type NtQueryInformationProcess = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
type NtSetSystemInformation = unsafe extern "system" fn(u32, *const c_void, u32) -> i32;

const PROCESS_BASIC_INFORMATION: u32 = 0;
const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 80;
const MEMORY_PURGE_STANDBY_LIST: u32 = 4;

fn ntdll(name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let m = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        GetProcAddress(m, name)
    }
}

fn nt_query() -> Option<NtQueryInformationProcess> {
    // SAFETY: same calling convention; the real signature is the one in the type alias.
    ntdll(s!("NtQueryInformationProcess")).map(|f| unsafe { std::mem::transmute(f) })
}

/// One running process.
struct Proc {
    pid: u32,
    parent: u32,
    path: String,
    cmdline: String,
}

/// All processes of one exe, e.g. every chrome.exe.
struct Group {
    /// Lower-case file name, e.g. "chrome.exe".
    key: String,
    /// File name as on disk.
    name: String,
    procs: Vec<Proc>,
    bytes: usize,
    /// In `game_boost_close` (false = picked because it uses a lot of memory).
    listed: bool,
}

/// An app to start again on "End game boost".
#[derive(Serialize, Deserialize)]
struct Relaunch {
    exe: String,
    args: String,
}

fn state_file() -> std::path::PathBuf {
    data_dir().join("gameboost.json")
}

/// A boost is active: "End game boost" will reopen what it closed.
pub fn active() -> bool {
    state_file().exists()
}

/// The overlay message from the last boost, for the UI thread.
pub fn take_result() -> Option<String> {
    RESULT.lock().unwrap().take()
}

fn file_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

fn fmt_bytes(b: usize) -> String {
    if b >= 1024 * MB {
        format!("{:.1} GB", b as f64 / (1024 * MB) as f64)
    } else {
        format!("{} MB", b / MB)
    }
}

pub(crate) fn image_path(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).ok()? };
    Some(String::from_utf16_lossy(&buf[..n as usize]))
}

fn parent_pid(q: NtQueryInformationProcess, h: HANDLE) -> u32 {
    // PROCESS_BASIC_INFORMATION (64-bit layout).
    #[repr(C)]
    #[derive(Default)]
    struct Pbi {
        exit_status: isize,
        peb: usize,
        affinity: usize,
        base_priority: isize,
        pid: usize,
        parent: usize,
    }
    let mut pbi = Pbi::default();
    let mut len = 0u32;
    let st = unsafe {
        q(h, PROCESS_BASIC_INFORMATION, &mut pbi as *mut Pbi as *mut c_void, std::mem::size_of::<Pbi>() as u32, &mut len)
    };
    if st == 0 { pbi.parent as u32 } else { 0 }
}

fn command_line(q: NtQueryInformationProcess, h: HANDLE) -> String {
    #[repr(C)]
    struct UnicodeString {
        len: u16,
        max: u16,
        buf: *const u16,
    }
    unsafe {
        let mut need = 0u32;
        q(h, PROCESS_COMMAND_LINE_INFORMATION, std::ptr::null_mut(), 0, &mut need);
        if need < std::mem::size_of::<UnicodeString>() as u32 || need > 1 << 20 {
            return String::new();
        }
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        if q(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr() as *mut c_void, need, &mut need) != 0 {
            return String::new();
        }
        let us = &*(buf.as_ptr() as *const UnicodeString);
        if us.buf.is_null() {
            return String::new();
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(us.buf, us.len as usize / 2))
    }
}

/// The command line without the program, e.g. `"C:\x\a.exe" /background` -> `/background`.
fn args_of(cmd: &str) -> String {
    let t = cmd.trim_start();
    let rest = match t.strip_prefix('"') {
        Some(r) => r.find('"').map_or("", |i| &r[i + 1..]),
        None => t.find(char::is_whitespace).map_or("", |i| &t[i..]),
    };
    rest.trim().to_string()
}

fn session_of(pid: u32) -> Option<u32> {
    let mut s = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut s).as_bool().then_some(s) }
}

/// Every process of this user's session, grouped by exe.
fn enum_groups() -> Vec<Group> {
    let mut pids = vec![0u32; 2048];
    let mut used = 0u32;
    loop {
        let cb = (pids.len() * 4) as u32;
        if unsafe { EnumProcesses(pids.as_mut_ptr(), cb, &mut used) }.is_err() {
            return Vec::new();
        }
        if used < cb {
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }
    pids.truncate(used as usize / 4);

    let me = unsafe { GetCurrentProcessId() };
    let Some(my_session) = session_of(me) else { return Vec::new() };
    let q = nt_query();
    let mut groups: Vec<Group> = Vec::new();
    for pid in pids {
        if pid == 0 || pid == me || session_of(pid) != Some(my_session) {
            continue;
        }
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { continue };
        let info = image_path(h).map(|path| {
            let mut pmc = PROCESS_MEMORY_COUNTERS {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ..Default::default()
            };
            let ws = if unsafe { GetProcessMemoryInfo(h, &mut pmc, pmc.cb) }.is_ok() { pmc.WorkingSetSize } else { 0 };
            let (parent, cmdline) = match q {
                Some(q) => (parent_pid(q, h), command_line(q, h)),
                None => (0, String::new()),
            };
            (Proc { pid, parent, path, cmdline }, ws)
        });
        unsafe {
            let _ = CloseHandle(h);
        }
        let Some((p, ws)) = info else { continue };
        let name = file_name(&p.path).to_string();
        let key = name.to_lowercase();
        match groups.iter_mut().find(|g| g.key == key) {
            Some(g) => {
                g.bytes += ws;
                g.procs.push(p);
            }
            None => groups.push(Group { key, name, procs: vec![p], bytes: ws, listed: false }),
        }
    }
    groups
}

/// Visible top-level windows as (pid, hwnd). `unowned_only` skips dialogs and other owned windows.
fn visible_windows(unowned_only: bool) -> Vec<(u32, HWND)> {
    struct Ctx {
        unowned_only: bool,
        out: Vec<(u32, HWND)>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        if IsWindowVisible(h).as_bool() && (!ctx.unowned_only || GetWindow(h, GW_OWNER).is_err()) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            ctx.out.push((pid, h));
        }
        TRUE
    }
    let mut ctx = Ctx { unowned_only, out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

/// The groups that Game boost would close, biggest first.
fn select(mut groups: Vec<Group>) -> Vec<Group> {
    let cfg = &shared().config;
    let lower = |v: &Vec<String>| v.iter().map(|s| s.trim().to_lowercase()).collect::<HashSet<_>>();
    let close = lower(&cfg.game_boost_close);
    let keep = lower(&cfg.game_boost_keep);
    let min = cfg.game_boost_min_mb as usize * MB;
    let windir = format!(
        "{}\\",
        std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).trim_end_matches('\\').to_lowercase()
    );
    let mut fg_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut fg_pid));
    }
    let prev_fg = PREV_FG.load(Ordering::Relaxed);
    groups.retain_mut(|g| {
        g.listed = close.contains(&g.key);
        let system = g.procs.iter().any(|p| p.path.to_lowercase().starts_with(&windir));
        let foreground = g.procs.iter().any(|p| p.pid == fg_pid || p.pid == prev_fg);
        (g.listed || g.bytes >= min)
            && !keep.contains(&g.key)
            && !system
            && !foreground
            && g.key != "explorer.exe"
            && g.key != "bulbasaur.exe"
    });
    groups.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    groups
}

/// Run command "gameboost": end the boost if one is active, otherwise start one.
pub fn run(owner: HWND) -> bool {
    if active() { end() } else { start(owner) }
}

const ID_OK: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_CHECK_BASE: u16 = 100;

struct DlgState {
    checked: Vec<bool>,
    accepted: bool,
    bg: HBRUSH,
}

unsafe extern "system" fn dlg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = &*(lp.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWL_USERDATA, cs.lpCreateParams as isize);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as u16;
            let state = &mut *(GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut DlgState);
            if id == ID_OK {
                state.accepted = true;
                let _ = DestroyWindow(hwnd);
            } else if id == ID_CANCEL {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let state = &*(GetWindowLongPtrW(hwnd, GWL_USERDATA) as *const DlgState);
            let hdc = HDC(wp.0 as _);
            let dark = ui::system_dark();
            let text_color = if dark { ui::rgb(243, 243, 243) } else { ui::rgb(26, 26, 26) };
            SetTextColor(hdc, text_color);
            SetBkColor(hdc, if dark { ui::rgb(32, 32, 32) } else { ui::rgb(250, 250, 250) });
            LRESULT(state.bg.0 as isize)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let state = &mut *(GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut DlgState);
            for (i, checked) in state.checked.iter_mut().enumerate() {
                let id = ID_CHECK_BASE + i as u16;
                if let Ok(cb) = windows::Win32::UI::WindowsAndMessaging::GetDlgItem(hwnd, id as i32) {
                    *checked = SendMessageW(cb, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED.0 as isize;
                }
            }
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Show a dialog with one checkbox per group. Returns which groups the user kept checked,
/// or `None` if the user cancelled.
fn pick_dialog(owner: HWND, groups: &[Group]) -> Option<Vec<bool>> {
    unsafe {
        let cls_name = wide("BulbasaurBoostDlg");
        let cls = WNDCLASSW {
            lpfnWndProc: Some(dlg_proc),
            hInstance: GetModuleHandleW(None).ok()?.into(),
            hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
            lpszClassName: pcwstr(&cls_name),
            hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                None, windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
            ).ok().unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&cls);

        let dark = ui::system_dark();
        let bg_color = if dark { ui::rgb(32, 32, 32) } else { ui::rgb(250, 250, 250) };
        let bg_brush = CreateSolidBrush(bg_color);

        let mut state = DlgState {
            checked: vec![true; groups.len()],
            accepted: false,
            bg: bg_brush,
        };

        let dpi_scale = |v: i32, dpi: u32| -> i32 { (v as i64 * dpi as i64 / 96) as i32 };

        let total: usize = groups.iter().map(|g| g.bytes).sum();
        let title = wide(&format!("Game boost \u{2014} ~{} to free", fmt_bytes(total)));

        let n = groups.len().min(15);
        let row_h_96 = 20i32;
        let pad_96 = 8i32;
        let btn_h_96 = 26i32;
        let header_h_96 = 16i32;
        let footer_h_96 = 28i32;
        let client_h_96 = pad_96 + header_h_96 + pad_96 + (n as i32 * row_h_96) + pad_96 + btn_h_96 + pad_96 + footer_h_96;
        let client_w_96 = 340i32;

        // Create at a temporary size; we resize after getting the DPI.
        let dlg = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            pcwstr(&cls_name),
            pcwstr(&title),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT, CW_USEDEFAULT,
            client_w_96, client_h_96,
            owner,
            None,
            cls.hInstance,
            Some(&mut state as *mut DlgState as *mut c_void),
        ).ok()?;

        let dpi = GetDpiForWindow(dlg);
        let f = ui::font(-dpi_scale(13, dpi), 400, "Segoe UI");
        let f_small = ui::font(-dpi_scale(11, dpi), 400, "Segoe UI");

        // Resize with correct DPI.
        let mut rc = windows::Win32::Foundation::RECT {
            left: 0, top: 0,
            right: dpi_scale(client_w_96, dpi),
            bottom: dpi_scale(client_h_96, dpi),
        };
        let _ = windows::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(
            &mut rc, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, false, WINDOW_EX_STYLE(0),
        );
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let sx = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
        );
        let sy = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
        );
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
            dlg, HWND::default(),
            (sx - w) / 2, (sy - h) / 2, w, h,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
        );

        let px = |v: i32| dpi_scale(v, dpi);
        let pad = px(pad_96);
        let row_h = px(row_h_96);
        let cw = px(client_w_96) - pad * 2;

        // Header.
        let header_text = wide("Uncheck apps you want to keep running:");
        let header = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("STATIC"), pcwstr(&header_text),
            WS_CHILD | WS_VISIBLE,
            pad, pad, cw, px(header_h_96),
            dlg, None, cls.hInstance, None,
        );
        if let Ok(h) = header { SendMessageW(h, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(0)); }

        // Checkboxes.
        let mut y = pad + px(header_h_96) + px(4);
        for (i, g) in groups.iter().take(n).enumerate() {
            let tag = if g.listed { "" } else { " (high mem)" };
            let label = wide(&format!("{}   {}{}", g.name, fmt_bytes(g.bytes), tag));
            let cb = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("BUTTON"), pcwstr(&label),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                pad, y, cw, row_h,
                dlg, HMENU((ID_CHECK_BASE + i as u16) as _), cls.hInstance, None,
            );
            if let Ok(h) = cb {
                SendMessageW(h, BM_SETCHECK, WPARAM(BST_CHECKED.0 as usize), LPARAM(0));
                SendMessageW(h, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(0));
            }
            y += row_h;
        }

        // Buttons.
        y += pad;
        let btn_w = px(90);
        let btn_h = px(btn_h_96);
        let gap = px(8);
        let bx = px(client_w_96) - pad - btn_w * 2 - gap;
        let ok = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("BUTTON"), w!("Boost"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            bx, y, btn_w, btn_h,
            dlg, HMENU(ID_OK as _), cls.hInstance, None,
        );
        if let Ok(h) = ok { SendMessageW(h, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(0)); }
        let cancel = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("BUTTON"), w!("Cancel"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            bx + btn_w + gap, y, btn_w, btn_h,
            dlg, HMENU(ID_CANCEL as _), cls.hInstance, None,
        );
        if let Ok(h) = cancel { SendMessageW(h, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(0)); }

        // Footer.
        y += btn_h + px(4);
        let footer_text = wide("Apps are asked to close first so they can save. Standby RAM is freed too.");
        let footer = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("STATIC"), pcwstr(&footer_text),
            WS_CHILD | WS_VISIBLE,
            pad, y, cw, px(footer_h_96),
            dlg, None, cls.hInstance, None,
        );
        if let Ok(h) = footer { SendMessageW(h, WM_SETFONT, WPARAM(f_small.0 as usize), LPARAM(0)); }

        // Dark title bar (Windows 10 1809+).
        if dark {
            windows::Win32::UI::WindowsAndMessaging::SetClassLongPtrW(
                dlg,
                windows::Win32::UI::WindowsAndMessaging::GCL_HBRBACKGROUND,
                bg_brush.0 as isize,
            );
            let _ = windows::Win32::UI::Controls::SetWindowTheme(dlg, w!("DarkMode_Explorer"), None);
            if let Ok(m) = GetModuleHandleW(w!("dwmapi.dll")) {
                type DwmSet = unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
                if let Some(fp) = GetProcAddress(m, s!("DwmSetWindowAttribute")) {
                    let fp: DwmSet = std::mem::transmute(fp);
                    let attr: u32 = 1;
                    fp(dlg, 20, &attr as *const u32 as *const c_void, 4);
                }
            }
        }

        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(dlg, SW_SHOW);
        let _ = SetForegroundWindow(dlg);
        if let Ok(h) = ok { let _ = SetFocus(h); }

        // Modal message loop.
        let mut msg = MSG::default();
        while windows::Win32::UI::WindowsAndMessaging::GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !windows::Win32::UI::WindowsAndMessaging::IsDialogMessageW(dlg, &msg).as_bool() {
                let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
                windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
            }
        }

        let _ = EnableWindow(owner, true);
        let _ = SetForegroundWindow(owner);
        let _ = DeleteObject(bg_brush);
        let _ = DeleteObject(f);
        let _ = DeleteObject(f_small);

        if state.accepted { Some(state.checked) } else { None }
    }
}

fn start(owner: HWND) -> bool {
    if RUNNING.load(Ordering::SeqCst) {
        return false;
    }
    let mut groups = select(enum_groups());
    if !groups.is_empty() {
        let checked = match pick_dialog(owner, &groups) {
            Some(c) => c,
            None => return false,
        };
        let mut i = 0;
        groups.retain(|_| { let keep = checked.get(i).copied().unwrap_or(false); i += 1; keep });
        if groups.is_empty() {
            return false;
        }
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    std::thread::spawn(move || {
        let msg = boost(groups);
        log(&msg);
        *RESULT.lock().unwrap() = Some(msg);
        RUNNING.store(false, Ordering::SeqCst);
        shared().post(WM_APP_BOOST);
    });
    true
}

/// Open `pid` for ending/waiting, but only if it is still the same program.
fn open_same(p: &Proc) -> Result<HANDLE, bool> {
    let rights: PROCESS_ACCESS_RIGHTS = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
    match unsafe { OpenProcess(rights, false, p.pid) } {
        Ok(h) => {
            if image_path(h).as_deref() == Some(p.path.as_str()) {
                Ok(h)
            } else {
                unsafe {
                    let _ = CloseHandle(h);
                }
                Err(false)
            }
        }
        // Err(true) = it exists but we may not touch it (elevated app, Bulbasaur not admin).
        Err(_) => Err(unsafe { GetLastError() } == ERROR_ACCESS_DENIED),
    }
}

fn exited(h: HANDLE) -> bool {
    unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 }
}

/// Close the groups, purge standby memory, save what to reopen. Returns the overlay message.
fn boost(groups: Vec<Group>) -> String {
    struct Open {
        group: usize,
        pid: u32,
        h: HANDLE,
    }
    let mut open: Vec<Open> = Vec::new();
    let mut denied = vec![false; groups.len()];
    for (gi, g) in groups.iter().enumerate() {
        for p in &g.procs {
            match open_same(p) {
                Ok(h) => open.push(Open { group: gi, pid: p.pid, h }),
                Err(d) => denied[gi] |= d,
            }
        }
    }

    // Windowed apps get WM_CLOSE (they can still ask to save); background-only ones are ended.
    let wins = visible_windows(true);
    let mut windowed = vec![false; groups.len()];
    for (gi, _) in groups.iter().enumerate() {
        let pids: HashSet<u32> = open.iter().filter(|o| o.group == gi).map(|o| o.pid).collect();
        for (pid, hwnd) in &wins {
            if pids.contains(pid) {
                windowed[gi] = true;
                unsafe {
                    let _ = PostMessageW(*hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
    for o in open.iter().filter(|o| !windowed[o.group]) {
        unsafe {
            let _ = TerminateProcess(o.h, 1);
        }
    }

    // Give windowed apps a moment to close themselves.
    let deadline = Instant::now() + CLOSE_WAIT;
    for o in open.iter().filter(|o| windowed[o.group]) {
        let left = deadline.saturating_duration_since(Instant::now());
        unsafe {
            WaitForSingleObject(o.h, left.as_millis() as u32);
        }
    }

    // An app still showing a window (e.g. "Save changes?") is left alone; otherwise its
    // leftover background processes are ended.
    let still: HashSet<u32> = visible_windows(false).into_iter().map(|(pid, _)| pid).collect();
    let mut kept_open = vec![false; groups.len()];
    for o in &open {
        if windowed[o.group] && !exited(o.h) && still.contains(&o.pid) {
            kept_open[o.group] = true;
        }
    }
    for o in &open {
        if !kept_open[o.group] && !exited(o.h) {
            unsafe {
                let _ = TerminateProcess(o.h, 1);
            }
        }
    }
    // Let ended processes release their memory before the standby purge.
    let deadline = Instant::now() + Duration::from_secs(2);
    for o in &open {
        unsafe {
            if !kept_open[o.group] {
                let left = deadline.saturating_duration_since(Instant::now());
                WaitForSingleObject(o.h, left.as_millis() as u32);
            }
            let _ = CloseHandle(o.h);
        }
    }

    // Save what to reopen: the main process of each closed app, with its original arguments.
    let mut relaunch: Vec<Relaunch> = Vec::new();
    let (mut closed, mut freed, mut failed) = (0usize, 0usize, 0usize);
    for (gi, g) in groups.iter().enumerate() {
        let had_handle = open.iter().any(|o| o.group == gi);
        if kept_open[gi] || (!had_handle && denied[gi]) {
            failed += 1;
            continue;
        }
        if !had_handle {
            continue; // it had already exited
        }
        closed += 1;
        freed += g.bytes;
        let pids: HashSet<u32> = g.procs.iter().map(|p| p.pid).collect();
        let mut seen = HashSet::new();
        // Chromium/Electron helpers carry "--type=..."; never restart those on their own.
        let roots = g.procs.iter().filter(|p| {
            g.procs.len() == 1 || (!pids.contains(&p.parent) && !p.cmdline.contains("--type="))
        });
        for p in roots {
            let args = args_of(&p.cmdline);
            if seen.insert((p.path.to_lowercase(), args.clone())) {
                relaunch.push(Relaunch { exe: p.path.clone(), args });
            }
        }
    }
    if !relaunch.is_empty() {
        if let Ok(s) = serde_json::to_string_pretty(&relaunch) {
            let _ = std::fs::write(state_file(), s);
        }
    }

    let purged = purge_standby();

    let mut parts = Vec::new();
    if closed > 0 {
        let apps = if closed == 1 { "app" } else { "apps" };
        parts.push(format!("Closed {closed} {apps} (~{})", fmt_bytes(freed)));
    } else {
        parts.push("Nothing to close".into());
    }
    if failed > 0 {
        parts.push(format!("{failed} left open"));
    }
    parts.push(if purged { "standby RAM freed".into() } else { "standby not freed (needs admin)".into() });
    parts.join(" · ")
}

/// Empty the standby page list (cached file data). Needs admin.
fn purge_standby() -> bool {
    crate::syscmd::enable_privilege(SE_PROF_SINGLE_PROCESS_NAME);
    let Some(f) = ntdll(s!("NtSetSystemInformation")) else { return false };
    // SAFETY: same calling convention; the real signature is the one in the type alias.
    let f: NtSetSystemInformation = unsafe { std::mem::transmute(f) };
    let cmd = MEMORY_PURGE_STANDBY_LIST;
    let st = unsafe { f(SYSTEM_MEMORY_LIST_INFORMATION, &cmd as *const u32 as *const c_void, 4) };
    if st != 0 {
        log(&format!("standby purge failed: NTSTATUS {st:#x}"));
    }
    st == 0
}

/// "End game boost": start the closed apps again, as the normal user.
fn end() -> bool {
    let path = state_file();
    let list: Vec<Relaunch> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    let mut n = 0;
    for r in &list {
        if crate::shell::exec(&r.exe, &r.args) {
            n += 1;
        } else {
            log(&format!("game boost: could not reopen {} {}", r.exe, r.args));
        }
    }
    let apps = if n == 1 { "app" } else { "apps" };
    *RESULT.lock().unwrap() = Some(format!("Game boost ended · reopened {n} {apps}"));
    shared().post(WM_APP_BOOST);
    true
}
