//! Global hotkey: RegisterHotKey, with a low-level keyboard hook as fallback.

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, HHOOK, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

use crate::state::{shared, WM_APP_TOGGLE};

pub const HOTKEY_ID: i32 = 1;
pub const BRIGHT_DOWN_ID: i32 = 2;
pub const BRIGHT_UP_ID: i32 = 3;
pub const FIREFOX_ID: i32 = 4;

static HOOK_MODS: AtomicU32 = AtomicU32::new(0);
static HOOK_VK: AtomicU32 = AtomicU32::new(0);

pub fn parse(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut vk = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "alt" => mods |= MOD_ALT,
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            "space" => vk = Some(0x20),
            "enter" => vk = Some(0x0D),
            "tab" => vk = Some(0x09),
            p if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => {
                vk = Some(p.as_bytes()[0].to_ascii_uppercase() as u32)
            }
            p if p.starts_with('f') && p[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                vk = Some(0x6F + p[1..].parse::<u32>().unwrap())
            }
            _ => return None,
        }
    }
    vk.map(|v| (mods, v))
}

fn down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

unsafe extern "system" fn ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && (wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN) {
        let k = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if k.vkCode == HOOK_VK.load(Ordering::Relaxed) {
            let m = HOT_KEY_MODIFIERS(HOOK_MODS.load(Ordering::Relaxed));
            let ok = (!m.contains(MOD_ALT) || down(VK_MENU.0))
                && (!m.contains(MOD_CONTROL) || down(VK_CONTROL.0))
                && (!m.contains(MOD_SHIFT) || down(VK_SHIFT.0))
                && (!m.contains(MOD_WIN) || down(VK_LWIN.0) || down(VK_RWIN.0));
            if ok {
                shared().post(WM_APP_TOGGLE);
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

/// Register a secondary hotkey that repeats while held (no hook fallback).
/// An empty spec means "disabled". Failures are only logged.
pub fn register_repeating(hwnd: HWND, id: i32, spec: &str) {
    register_secondary(hwnd, id, spec, HOT_KEY_MODIFIERS(0));
}

/// Like `register_repeating`, but holding the key fires only once.
pub fn register_once(hwnd: HWND, id: i32, spec: &str) {
    register_secondary(hwnd, id, spec, MOD_NOREPEAT);
}

fn register_secondary(hwnd: HWND, id: i32, spec: &str, extra: HOT_KEY_MODIFIERS) {
    if spec.trim().is_empty() {
        return;
    }
    let Some((mods, vk)) = parse(spec) else {
        crate::util::log(&format!("invalid hotkey '{spec}'"));
        return;
    };
    if unsafe { RegisterHotKey(hwnd, id, mods | extra, vk) }.is_err() {
        crate::util::log(&format!("RegisterHotKey failed for '{spec}' (shortcut taken?)"));
    }
}

/// Returns false if the hotkey string is invalid or could not be registered at all.
pub fn register(hwnd: HWND, spec: &str) -> bool {
    let Some((mods, vk)) = parse(spec) else {
        crate::util::log(&format!("invalid hotkey '{spec}'"));
        return false;
    };
    unsafe {
        if RegisterHotKey(hwnd, HOTKEY_ID, mods | MOD_NOREPEAT, vk).is_ok() {
            return true;
        }
        crate::util::log("RegisterHotKey failed (shortcut taken?), using keyboard hook instead");
        HOOK_MODS.store(mods.0, Ordering::Relaxed);
        HOOK_VK.store(vk, Ordering::Relaxed);
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_proc), None, 0).is_ok()
    }
}
