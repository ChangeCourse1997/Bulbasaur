//! Built-in system commands: lock, sleep, restart, shut down, sign out, empty recycle bin,
//! dark/light mode, game boost.

use std::ffi::c_void;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LUID, WPARAM};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_HYBRID_SHUTDOWN, EWX_LOGOFF, EWX_POWEROFF, EWX_REBOOT,
    EWX_SHUTDOWN, SHTDN_REASON_FLAG_PLANNED,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::SHEmptyRecycleBinW;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, SendMessageTimeoutW, HWND_BROADCAST, IDYES, MB_ICONQUESTION, MB_SETFOREGROUND,
    MB_YESNO, MB_DEFBUTTON2, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

use crate::util::{pcwstr, wide};

pub struct Cmd {
    pub id: &'static str,
    pub detail: &'static str,
    /// Segoe Fluent Icons glyph.
    pub glyph: &'static str,
    /// Lower-case names it matches; the first is also its display name (capitalised).
    pub words: &'static [&'static str],
}

pub const CMDS: &[Cmd] = &[
    Cmd { id: "lock", detail: "Lock the PC", glyph: "\u{E72E}", words: &["lock", "lock screen"] },
    Cmd { id: "sleep", detail: "Put the PC to sleep", glyph: "\u{E708}", words: &["sleep", "suspend"] },
    Cmd { id: "restart", detail: "Restart the PC (asks first)", glyph: "\u{E777}", words: &["restart", "reboot"] },
    Cmd { id: "shutdown", detail: "Shut down the PC (asks first)", glyph: "\u{E7E8}", words: &["shut down", "shutdown", "power off", "turn off"] },
    Cmd { id: "signout", detail: "Sign out of Windows (asks first)", glyph: "\u{E748}", words: &["sign out", "log off", "log out", "logout"] },
    Cmd { id: "emptybin", detail: "Empty the Recycle Bin", glyph: "\u{E74D}", words: &["empty recycle bin", "empty bin", "empty trash"] },
    Cmd { id: "theme", detail: "Switch Windows between dark and light mode", glyph: "\u{E793}", words: &["dark mode", "light mode", "toggle theme"] },
    Cmd { id: "gameboost", detail: "Close background apps and free RAM for gaming (asks first)", glyph: crate::gameboost::GLYPH, words: &["game boost", "gaming mode", "boost", "end game boost"] },
];

/// Display name; the theme and game boost commands say which way they will switch.
pub fn name(c: &Cmd) -> String {
    if c.id == "theme" {
        return if crate::ui::system_dark() { "Switch to light mode" } else { "Switch to dark mode" }.into();
    }
    if c.id == "gameboost" && crate::gameboost::active() {
        return "End game boost".into();
    }
    let n = c.words[0];
    let mut s = n[..1].to_uppercase();
    s.push_str(&n[1..]);
    s
}

pub fn detail(c: &Cmd) -> String {
    if c.id == "gameboost" && crate::gameboost::active() {
        return "Reopen the apps that Game boost closed".into();
    }
    c.detail.into()
}

pub(crate) fn confirm(owner: HWND, text: &str) -> bool {
    let t = wide(text);
    unsafe {
        MessageBoxW(
            owner,
            pcwstr(&t),
            w!("Bulbasaur"),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        ) == IDYES
    }
}

/// Enable a privilege the process token already holds (e.g. shutdown).
pub(crate) fn enable_privilege(name: PCWSTR) {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok).is_err() {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid).is_ok() {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            let _ = AdjustTokenPrivileges(tok, false, Some(&tp), 0, None, None);
        }
        let _ = CloseHandle(tok);
    }
}

fn exit_windows(flags: windows::Win32::System::Shutdown::EXIT_WINDOWS_FLAGS) {
    enable_privilege(SE_SHUTDOWN_NAME);
    unsafe {
        if let Err(e) = ExitWindowsEx(flags, SHTDN_REASON_FLAG_PLANNED) {
            crate::util::log(&format!("ExitWindowsEx failed: {e}"));
        }
    }
}

fn set_dark(dark: bool) {
    let v: u32 = if dark { 0 } else { 1 };
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    unsafe {
        for name in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                REG_DWORD.0,
                Some(&v as *const u32 as *const c_void),
                4,
            );
        }
    }
    // Tell Explorer and apps; some windows are slow to answer, so don't block the UI.
    std::thread::spawn(|| unsafe {
        let s = wide("ImmersiveColorSet");
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(s.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            200,
            None,
        );
    });
}

/// Run command `id`. Returns false if it was cancelled or unknown.
pub fn run(id: &str, owner: HWND) -> bool {
    unsafe {
        match id {
            "lock" => LockWorkStation().is_ok(),
            "sleep" => {
                enable_privilege(SE_SHUTDOWN_NAME);
                // Let the popup disappear before the screen goes dark.
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let _ = SetSuspendState(false, false, false);
                });
                true
            }
            "restart" => {
                if !confirm(owner, "Restart the PC now?") {
                    return false;
                }
                exit_windows(EWX_REBOOT);
                true
            }
            "shutdown" => {
                if !confirm(owner, "Shut down the PC now?") {
                    return false;
                }
                // Same as Start > Shut down (keeps Fast Startup working).
                exit_windows(EWX_SHUTDOWN | EWX_POWEROFF | EWX_HYBRID_SHUTDOWN);
                true
            }
            "signout" => {
                if !confirm(owner, "Sign out of Windows now?") {
                    return false;
                }
                exit_windows(EWX_LOGOFF);
                true
            }
            // Windows shows its own "are you sure" dialog.
            "emptybin" => {
                let _ = SHEmptyRecycleBinW(owner, PCWSTR::null(), 0);
                true
            }
            "theme" => {
                set_dark(!crate::ui::system_dark());
                true
            }
            "gameboost" => crate::gameboost::run(owner),
            _ => false,
        }
    }
}
