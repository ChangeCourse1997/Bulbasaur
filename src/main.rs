//! Bulbasaur: Spotlight-style quick search for Windows.
//!
//!   bulbasaur.exe              run (Alt+Space opens the search box)
//!   bulbasaur.exe --install    start automatically at sign-in, elevated, without a UAC prompt
//!   bulbasaur.exe --uninstall  remove the startup task
//!   bulbasaur.exe --query "x"  start (if needed) and open the search box with "x" typed

#![windows_subsystem = "windows"]

mod apps;
mod bench;
mod brightness;
mod calc;
mod config;
mod firefox;
mod gameboost;
mod hotkey;
mod index;
mod osd;
mod rank;
mod search;
mod settings;
mod shell;
mod state;
mod syscmd;
mod ui;
mod util;

use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};

use crate::util::{pcwstr, wide};

/// Single-instance guard. None = another instance is already running.
fn acquire_instance() -> Option<HANDLE> {
    let name = wide("Local\\Bulbasaur.SingleInstance");
    unsafe {
        match CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(h);
                    None
                } else {
                    Some(h)
                }
            }
            // Access denied: the running instance is elevated and we are not.
            Err(_) => None,
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a.eq_ignore_ascii_case(f));

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    if has("--install") {
        shell::install();
        return;
    }
    if has("--uninstall") {
        shell::uninstall();
        return;
    }

    if has("--quit") {
        // Ask the running instance to exit (works even when it runs as admin).
        ui::signal_existing(state::WM_APP_QUIT);
        return;
    }

    let elevated = util::is_elevated();
    let Some(mut mutex) = acquire_instance() else {
        ui::signal_existing(state::WM_APP_TOGGLE);
        return;
    };

    // Started normally but the elevated startup task exists: hand over to it (no UAC prompt).
    if !elevated && !has("--no-elevate") && shell::task_exists() {
        unsafe {
            let _ = CloseHandle(mutex);
        }
        if shell::run_task() {
            return;
        }
        match acquire_instance() {
            Some(m) => mutex = m,
            None => return,
        }
    }

    let config = config::load();
    let history = rank::History::load();
    let (tx, rx) = std::sync::mpsc::channel();
    state::init(config, elevated, history, tx);

    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let _ = rayon::ThreadPoolBuilder::new().num_threads(threads).build_global();

    if has("--selftest-launch") {
        // Launches `whoami /groups` the same way results are opened, to verify that an
        // elevated Bulbasaur still starts programs as the normal (non-admin) user.
        let out = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "launch.txt".into());
        let ok = shell::exec("cmd.exe", &format!("/c whoami /groups > \"{out}\""));
        let _ = std::fs::write(format!("{out}.status"), format!("elevated={elevated} launched={ok}"));
        std::process::exit(0);
    }
    if has("--bench") {
        let rest: Vec<String> = args.iter().filter(|a| !a.starts_with("--")).cloned().collect();
        bench::run(&rest);
        std::process::exit(0);
    }

    std::thread::spawn(move || search::worker(rx));
    let hwnd = ui::create();

    let hk = state::shared().config.hotkey.clone();
    if !hotkey::register(hwnd, &hk) {
        let t = wide(&format!(
            "Could not register the shortcut \"{hk}\".\nUse the tray icon, or change \"hotkey\" in %LOCALAPPDATA%\\Bulbasaur\\config.toml."
        ));
        let c = wide("Bulbasaur");
        unsafe {
            MessageBoxW(HWND::default(), pcwstr(&t), pcwstr(&c), MB_OK | MB_ICONWARNING);
        }
    }

    let cfg = &state::shared().config;
    hotkey::register_repeating(hwnd, hotkey::BRIGHT_DOWN_ID, &cfg.brightness_down);
    hotkey::register_repeating(hwnd, hotkey::BRIGHT_UP_ID, &cfg.brightness_up);
    hotkey::register_once(hwnd, hotkey::FIREFOX_ID, &cfg.firefox_hotkey);

    std::thread::spawn(move || index::run_indexer(elevated));
    apps::refresh_async(Duration::ZERO);

    // `--query "text"`: open the popup with text already typed.
    if let Some(pos) = args.iter().position(|a| a.eq_ignore_ascii_case("--query")) {
        if let Some(q) = args.get(pos + 1) {
            ui::show_with_text(hwnd, q);
        }
    }

    ui::run_loop();
    unsafe {
        let _ = CloseHandle(mutex);
    }
    // Background threads may be blocked in the kernel (journal read): exit hard.
    std::process::exit(0);
}
