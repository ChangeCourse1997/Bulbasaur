//! Opening things, clipboard, and the logon task (install/uninstall).
//!
//! When Bulbasaur runs elevated (needed to read the MFT), anything it launched directly would
//! also run as admin. Instead we ask Explorer (which runs as the normal user) to launch it.

use windows::core::{Interface, BSTR, VARIANT};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Com::{CoCreateInstance, IDispatch, IServiceProvider, CLSCTX_LOCAL_SERVER};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, ShellExecuteW, ShellWindows,
    CSIDL_DESKTOP, SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, MessageBoxW, PostMessageW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, SW_SHOWNORMAL,
};

use crate::state::shared;
use crate::util::{data_dir, hidden_cmd, is_elevated, pcwstr, wide, APP_NAME};

const TASK: &str = "Bulbasaur";

unsafe fn exec_via_explorer(file: &str, args: &str) -> windows::core::Result<()> {
    let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
    let loc = VARIANT::from(CSIDL_DESKTOP as i32);
    let empty = VARIANT::default();
    let mut hwnd = 0i32;
    let disp: IDispatch = sw.FindWindowSW(&loc, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
    let sp: IServiceProvider = disp.cast()?;
    let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
    let view = browser.QueryActiveShellView()?;
    let bg: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
    let fv: IShellFolderViewDual = bg.cast()?;
    let app = fv.Application()?;
    let sd: IShellDispatch2 = app.cast()?;
    sd.ShellExecute(
        &BSTR::from(file),
        &VARIANT::from(BSTR::from(args)),
        &VARIANT::from(BSTR::from("")),
        &VARIANT::from(BSTR::from("")),
        &VARIANT::from(SW_SHOWNORMAL.0),
    )
}

fn shell_exec(file: &str, args: &str) -> bool {
    unsafe {
        if shared().elevated {
            match exec_via_explorer(file, args) {
                Ok(()) => return true,
                Err(e) => crate::util::log(&format!("launch via Explorer failed ({e}), launching directly")),
            }
        }
        let f = wide(file);
        let a = wide(args);
        let r = ShellExecuteW(
            HWND::default(),
            pcwstr(&wide("open")),
            pcwstr(&f),
            if args.is_empty() { windows::core::PCWSTR::null() } else { pcwstr(&a) },
            windows::core::PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        r.0 as isize > 32
    }
}

/// Launch a program with arguments (unelevated, like `open`).
pub fn exec(file: &str, args: &str) -> bool {
    shell_exec(file, args)
}

pub fn open(target: &str) -> bool {
    shell_exec(target, "")
}

/// Code.exe: `vscode_path` from config, else the usual per-user / per-machine installs.
fn vscode_exe() -> Option<String> {
    let cfg = crate::util::expand_env(&shared().config.vscode_path);
    if !cfg.trim().is_empty() {
        return std::path::Path::new(&cfg).is_file().then_some(cfg);
    }
    let mut c = Vec::new();
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        c.push(format!("{la}\\Programs\\Microsoft VS Code\\Code.exe"));
        c.push(format!("{la}\\Programs\\Microsoft VS Code Insiders\\Code - Insiders.exe"));
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(pf) = std::env::var(var) {
            c.push(format!("{pf}\\Microsoft VS Code\\Code.exe"));
        }
    }
    c.into_iter().find(|p| std::path::Path::new(p).is_file())
}

/// Open a folder in VS Code; for a file, open its folder with that file showing.
pub fn open_in_vscode(path: &str, is_dir: bool) -> bool {
    let Some(code) = vscode_exe() else {
        msg(
            "VS Code was not found.\nSet \"vscode_path\" in %LOCALAPPDATA%\\Bulbasaur\\config.toml to the full path of Code.exe.",
            true,
        );
        return false;
    };
    // Quote an argument; a trailing backslash ("C:\") would escape the closing quote.
    let q = |s: &str| {
        let s = s.trim_end_matches('\\');
        if s.ends_with(':') { format!("\"{s}\\.\"") } else { format!("\"{s}\"") }
    };
    let args = if is_dir {
        q(path)
    } else {
        match path.rfind('\\') {
            Some(p) => format!("{} {}", q(&path[..p]), q(path)),
            None => q(path),
        }
    };
    shell_exec(&code, &args)
}

pub fn reveal(path: &str) -> bool {
    shell_exec("explorer.exe", &format!("/select,\"{path}\""))
}

pub fn copy_text(hwnd: HWND, s: &str) {
    let w = wide(s);
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                let _ = GlobalUnlock(h);
                const CF_UNICODETEXT: u32 = 13;
                let _ = SetClipboardData(CF_UNICODETEXT, HANDLE(h.0));
            }
        }
        let _ = CloseClipboard();
    }
}

// ------------------------------------------------------------------ logon task

fn msg(text: &str, error: bool) {
    let t = wide(text);
    let c = wide(APP_NAME);
    unsafe {
        MessageBoxW(
            HWND::default(),
            pcwstr(&t),
            pcwstr(&c),
            MB_OK | if error { MB_ICONERROR } else { MB_ICONINFORMATION },
        );
    }
}

fn relaunch_elevated(arg: &str) {
    let exe = std::env::current_exe().unwrap_or_default();
    let e = wide(&exe.to_string_lossy());
    let a = wide(arg);
    unsafe {
        ShellExecuteW(HWND::default(), pcwstr(&wide("runas")), pcwstr(&e), pcwstr(&a), windows::core::PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Ask a running instance to exit (used before (re)starting via the task).
fn stop_running() {
    unsafe {
        if let Ok(h) = FindWindowW(pcwstr(&wide(crate::ui::CLASS_NAME)), windows::core::PCWSTR::null()) {
            let _ = PostMessageW(h, crate::state::WM_APP_QUIT, None, None);
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
    }
}

pub fn install() {
    if !is_elevated() {
        relaunch_elevated("--install");
        return;
    }
    let exe = std::env::current_exe().unwrap_or_default().to_string_lossy().to_string();
    let user = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    );
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Bulbasaur quick search (Alt+Space)</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{exe}"</Command></Exec></Actions>
</Task>"#,
        user = xml_escape(&user),
        exe = xml_escape(&exe)
    );
    let path = data_dir().join("task.xml");
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if let Err(e) = std::fs::write(&path, bytes) {
        msg(&format!("Could not write {}: {e}", path.display()), true);
        return;
    }
    let out = hidden_cmd("schtasks.exe")
        .args(["/Create", "/TN", TASK, "/XML"])
        .arg(&path)
        .arg("/F")
        .output();
    let _ = std::fs::remove_file(&path);
    match out {
        Ok(o) if o.status.success() => {
            stop_running();
            let _ = run_task();
            msg(
                "Installed. Bulbasaur now starts automatically when you sign in (with admin rights, no UAC prompt).\n\nIt is running now: press Alt+Space to search.",
                false,
            );
        }
        Ok(o) => msg(
            &format!("schtasks failed:\n{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
            true,
        ),
        Err(e) => msg(&format!("Could not run schtasks: {e}"), true),
    }
}

pub fn uninstall() {
    if !is_elevated() {
        relaunch_elevated("--uninstall");
        return;
    }
    stop_running();
    let ok = hidden_cmd("schtasks.exe")
        .args(["/Delete", "/TN", TASK, "/F"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        msg("Uninstalled: Bulbasaur will no longer start at sign-in.\nYour settings are in %LOCALAPPDATA%\\Bulbasaur.", false);
    } else {
        msg("The startup task was not found (already uninstalled?).", true);
    }
}

pub fn task_exists() -> bool {
    hidden_cmd("schtasks.exe")
        .args(["/Query", "/TN", TASK])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn run_task() -> bool {
    hidden_cmd("schtasks.exe")
        .args(["/Run", "/TN", TASK])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}
