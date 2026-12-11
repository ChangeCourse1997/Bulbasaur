//! Game boost: close background apps that use a lot of memory, free the standby list, and bring
//! the closed apps back afterwards ("End game boost").
//!
//! Nothing here runs until the command is used. Closing runs on a short-lived thread that exits
//! when it is done (about 3 s).

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{s, w, PCSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, TRUE, WAIT_OBJECT_0,
    WPARAM,
};
use windows::Win32::Security::SE_PROF_SINGLE_PROCESS_NAME;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::ProcessStatus::{EnumProcesses, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, GW_OWNER, WM_CLOSE,
};

use crate::state::{shared, WM_APP_BOOST};
use crate::util::{data_dir, log};

/// Segoe Fluent Icons "Game" glyph.
pub const GLYPH: &str = "\u{E7FC}";
/// How long apps get to close after WM_CLOSE before leftovers are ended.
const CLOSE_WAIT: Duration = Duration::from_secs(3);
const MB: usize = 1024 * 1024;

static RUNNING: AtomicBool = AtomicBool::new(false);
static RESULT: Mutex<Option<String>> = Mutex::new(None);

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
    groups.retain_mut(|g| {
        g.listed = close.contains(&g.key);
        let system = g.procs.iter().any(|p| p.path.to_lowercase().starts_with(&windir));
        let foreground = fg_pid != 0 && g.procs.iter().any(|p| p.pid == fg_pid);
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

fn start(owner: HWND) -> bool {
    if RUNNING.load(Ordering::SeqCst) {
        return false;
    }
    let groups = select(enum_groups());
    if !groups.is_empty() {
        let total: usize = groups.iter().map(|g| g.bytes).sum();
        let mut text = format!("Close these apps to free about {} of RAM?\n\n", fmt_bytes(total));
        const SHOWN: usize = 15;
        for g in groups.iter().take(SHOWN) {
            let tag = if g.listed { "" } else { "   (uses a lot of memory)" };
            text.push_str(&format!("   {}   {}{}\n", g.name, fmt_bytes(g.bytes), tag));
        }
        if groups.len() > SHOWN {
            text.push_str(&format!("   … and {} more\n", groups.len() - SHOWN));
        }
        text.push_str(
            "\nApps are asked to close first, so they can still ask to save. \
             Standby RAM is freed too.\nRun \"End game boost\" afterwards to reopen them.",
        );
        if !crate::syscmd::confirm(owner, &text) {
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
