//! The popup (search box + result list, plain GDI) and the tray icon.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, COLORREF, ERROR_SUCCESS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontIndirectW,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW,
    GetStockObject, InvalidateRect, MonitorFromPoint, RoundRect, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER,
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HBRUSH,
    HDC, HFONT, LOGFONTW, MONITORINFO, MONITOR_DEFAULTTONEAREST, NULL_PEN, PAINTSTRUCT,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::ApplicationInstallationAndServicing::{
    ActivateActCtx, CreateActCtxW, ACTCTXW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETCUEBANNER, EM_SETSEL};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, SHParseDisplayName, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_PIDL, SHGFI_USEFILEATTRIBUTES,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::search::{self, Hit};
use crate::state::*;
use crate::util::{data_dir, make_icon, wide};
use crate::{apps, brightness, hotkey, osd, shell, syscmd};

pub const CLASS_NAME: &str = "BulbasaurWnd";
const ID_EDIT: usize = 100;
const CMD_SHOW: usize = 200;
const CMD_REBUILD: usize = 201;
const CMD_CONFIG: usize = 202;
const CMD_EXIT: usize = 203;

// Layout in 96-DPI pixels.
const WIDTH: i32 = 720;
const HEADER: i32 = 60;
const ROW: i32 = 52;
const PAD: i32 = 6;
const ICON: i32 = 32;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

struct Theme {
    bg: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    sel: COLORREF,
    sep: COLORREF,
}

pub(crate) fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

struct Ui {
    hwnd: HWND,
    edit: HWND,
    dpi: u32,
    f_edit: HFONT,
    f_name: HFONT,
    f_path: HFONT,
    f_glyph: HFONT,
    f_icon: HFONT,
    theme: Theme,
    bg_brush: HBRUSH,
    hits: Vec<Hit>,
    sel: usize,
    top: usize,
    icons: HashMap<String, HICON>,
    visible: bool,
    query_empty: bool,
    work: RECT,
    tray_icon: HICON,
    last_mouse: (i32, i32),
    rows_cfg: usize,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Run `f` with the UI state. Returns None if the state is busy (re-entrant message).
fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|c| match c.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })
}

pub(crate) fn font(height: i32, weight: i32, face: &str) -> HFONT {
    let mut lf = LOGFONTW {
        lfHeight: height,
        lfWeight: weight,
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        ..Default::default()
    };
    for (i, c) in face.encode_utf16().take(31).enumerate() {
        lf.lfFaceName[i] = c;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

pub(crate) fn system_dark() -> bool {
    let mut v: u32 = 1;
    let mut sz = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut c_void),
            Some(&mut sz),
        )
    };
    r == ERROR_SUCCESS && v == 0
}

pub(crate) fn draw_text(hdc: HDC, s: &str, r: &mut RECT, fmt: DRAW_TEXT_FORMAT) {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    if v.is_empty() {
        return;
    }
    unsafe {
        DrawTextW(hdc, &mut v, r, fmt | DT_NOPREFIX);
    }
}

fn get_text(edit: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(edit);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(edit, &mut buf);
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

fn load_icon(key: &str) -> HICON {
    unsafe {
        let mut sfi = SHFILEINFOW::default();
        let size = std::mem::size_of::<SHFILEINFOW>() as u32;
        let flags = SHGFI_ICON | SHGFI_LARGEICON;
        let by_ext = |ext: &str, attr: FILE_FLAGS_AND_ATTRIBUTES, sfi: &mut SHFILEINFOW| {
            let w = wide(ext);
            SHGetFileInfoW(PCWSTR(w.as_ptr()), attr, Some(sfi), size, flags | SHGFI_USEFILEATTRIBUTES);
        };
        if key == "folder" {
            by_ext("folder", FILE_ATTRIBUTE_DIRECTORY, &mut sfi);
        } else if let Some(ext) = key.strip_prefix("ext:") {
            by_ext(ext, FILE_ATTRIBUTE_NORMAL, &mut sfi);
        } else if let Some(p) = key.strip_prefix("path:") {
            let w = wide(p);
            SHGetFileInfoW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), size, flags);
            if sfi.hIcon.is_invalid() {
                let ext = format!(".{}", crate::rank::ext_of(p));
                by_ext(&ext, FILE_ATTRIBUTE_NORMAL, &mut sfi);
            }
        } else if let Some(id) = key.strip_prefix("app:") {
            let w = wide(&format!("shell:AppsFolder\\{id}"));
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None).is_ok() && !pidl.is_null() {
                SHGetFileInfoW(
                    PCWSTR(pidl as *const u16),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut sfi),
                    size,
                    flags | SHGFI_PIDL,
                );
                CoTaskMemFree(Some(pidl as *const c_void));
            }
        }
        sfi.hIcon
    }
}

impl Ui {
    fn px(&self, v: i32) -> i32 {
        (v as i64 * self.dpi as i64 / 96) as i32
    }

    fn rows_shown(&self) -> usize {
        if !self.hits.is_empty() {
            self.hits.len().min(self.rows_cfg)
        } else if !self.query_empty {
            1
        } else {
            0
        }
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let y0 = self.px(HEADER) + self.px(PAD);
        if y < y0 {
            return None;
        }
        let r = ((y - y0) / self.px(ROW)) as usize;
        let i = self.top + r;
        (r < self.rows_shown() && i < self.hits.len()).then_some(i)
    }

    fn clear_icons(&mut self) {
        for (_, h) in self.icons.drain() {
            if !h.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(h);
                }
            }
        }
    }

    fn icon(&mut self, key: &str) -> HICON {
        if let Some(&h) = self.icons.get(key) {
            return h;
        }
        if self.icons.len() > 400 {
            self.clear_icons();
        }
        let h = load_icon(key);
        self.icons.insert(key.to_string(), h);
        h
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi.max(96);
        unsafe {
            for f in [self.f_edit, self.f_name, self.f_path, self.f_glyph, self.f_icon] {
                if !f.is_invalid() {
                    let _ = DeleteObject(f);
                }
            }
        }
        self.f_edit = font(-self.px(22), 400, "Segoe UI");
        self.f_name = font(-self.px(15), 400, "Segoe UI");
        self.f_path = font(-self.px(12), 400, "Segoe UI");
        self.f_glyph = font(-self.px(18), 400, "Segoe Fluent Icons");
        self.f_icon = font(-self.px(24), 400, "Segoe Fluent Icons");
        unsafe {
            SendMessageW(self.edit, WM_SETFONT, WPARAM(self.f_edit.0 as usize), LPARAM(0));
        }
    }

    fn set_theme(&mut self) {
        let dark = system_dark();
        self.theme = if dark {
            Theme {
                bg: rgb(32, 32, 32),
                text: rgb(243, 243, 243),
                dim: rgb(160, 160, 160),
                sel: rgb(56, 56, 62),
                sep: rgb(58, 58, 58),
            }
        } else {
            Theme {
                bg: rgb(250, 250, 250),
                text: rgb(26, 26, 26),
                dim: rgb(105, 105, 105),
                sel: rgb(226, 231, 240),
                sep: rgb(224, 224, 224),
            }
        };
        unsafe {
            if !self.bg_brush.is_invalid() {
                let _ = DeleteObject(self.bg_brush);
            }
            self.bg_brush = CreateSolidBrush(self.theme.bg);
            let b = BOOL::from(dark);
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &b as *const BOOL as *const c_void,
                4,
            );
        }
    }

    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let (w, h) = (rc.right, rc.bottom);
            let mdc = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(mdc, bmp);
            FillRect(mdc, &rc, self.bg_brush);
            SetBkMode(mdc, TRANSPARENT);

            // search glyph
            SelectObject(mdc, self.f_glyph);
            SetTextColor(mdc, self.theme.dim);
            let mut r = RECT { left: self.px(14), top: 0, right: self.px(50), bottom: self.px(HEADER) };
            draw_text(mdc, "\u{E721}", &mut r, DT_SINGLELINE | DT_VCENTER | DT_CENTER);

            // indexing indicator (top right)
            let sh = shared();
            if sh.indexing.load(Ordering::Relaxed) {
                SelectObject(mdc, self.f_path);
                let mut r = RECT { left: w - self.px(120), top: 0, right: w - self.px(18), bottom: self.px(HEADER) };
                draw_text(mdc, "Indexing…", &mut r, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
            }

            let rows = self.rows_shown();
            if rows > 0 {
                let br = CreateSolidBrush(self.theme.sep);
                let line = RECT { left: 0, top: self.px(HEADER) - 1, right: w, bottom: self.px(HEADER) };
                FillRect(mdc, &line, br);
                let _ = DeleteObject(br);
            }
            let y0 = self.px(HEADER) + self.px(PAD);
            if self.hits.is_empty() && rows == 1 {
                let msg = if sh.indexing.load(Ordering::Relaxed) {
                    sh.status()
                } else {
                    "No results".to_string()
                };
                SelectObject(mdc, self.f_name);
                SetTextColor(mdc, self.theme.dim);
                let mut r = RECT { left: self.px(64), top: y0, right: w - self.px(20), bottom: y0 + self.px(ROW) };
                draw_text(mdc, &msg, &mut r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            }
            for row in 0..rows {
                let i = self.top + row;
                if i >= self.hits.len() {
                    break;
                }
                let hit = self.hits[i].clone();
                let y = y0 + row as i32 * self.px(ROW);
                if i == self.sel {
                    let br = CreateSolidBrush(self.theme.sel);
                    let ob = SelectObject(mdc, br);
                    let op = SelectObject(mdc, GetStockObject(NULL_PEN));
                    let _ = RoundRect(
                        mdc,
                        self.px(8),
                        y + self.px(2),
                        w - self.px(8),
                        y + self.px(ROW) - self.px(2),
                        self.px(12),
                        self.px(12),
                    );
                    SelectObject(mdc, op);
                    SelectObject(mdc, ob);
                    let _ = DeleteObject(br);
                }
                if let Some(g) = hit.icon.strip_prefix("glyph:") {
                    SelectObject(mdc, self.f_icon);
                    SetTextColor(mdc, self.theme.text);
                    let mut r = RECT { left: self.px(22), top: y, right: self.px(22 + ICON), bottom: y + self.px(ROW) };
                    draw_text(mdc, g, &mut r, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                } else {
                    let icon = self.icon(&hit.icon);
                    if !icon.is_invalid() {
                        let s = self.px(ICON);
                        let _ = DrawIconEx(mdc, self.px(22), y + (self.px(ROW) - s) / 2, icon, s, s, 0, HBRUSH::default(), DI_NORMAL);
                    }
                }
                let text_l = self.px(66);
                let text_r = w - self.px(110);
                SelectObject(mdc, self.f_name);
                SetTextColor(mdc, self.theme.text);
                let mut r = RECT { left: text_l, top: y + self.px(6), right: text_r, bottom: y + self.px(28) };
                draw_text(mdc, &hit.name, &mut r, DT_SINGLELINE | DT_END_ELLIPSIS);
                SelectObject(mdc, self.f_path);
                SetTextColor(mdc, self.theme.dim);
                let mut r = RECT { left: text_l, top: y + self.px(28), right: text_r, bottom: y + self.px(46) };
                draw_text(mdc, &hit.detail, &mut r, DT_SINGLELINE | DT_PATH_ELLIPSIS);
                let mut r = RECT { left: w - self.px(106), top: y, right: w - self.px(22), bottom: y + self.px(ROW) };
                draw_text(mdc, &hit.label, &mut r, DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_END_ELLIPSIS);
            }

            let _ = BitBlt(hdc, 0, 0, w, h, mdc, 0, 0, SRCCOPY);
            SelectObject(mdc, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mdc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }
}

fn enable_visual_styles() {
    // Activation context for Common Controls v6 (cue banner text, modern edit box).
    const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
      processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
</assembly>"#;
    let path = data_dir().join("controls.manifest");
    if std::fs::read_to_string(&path).map(|s| s != MANIFEST).unwrap_or(true) {
        let _ = std::fs::write(&path, MANIFEST);
    }
    let w = wide(&path.to_string_lossy());
    let ctx = ACTCTXW {
        cbSize: std::mem::size_of::<ACTCTXW>() as u32,
        lpSource: PCWSTR(w.as_ptr()),
        ..Default::default()
    };
    unsafe {
        if let Ok(h) = CreateActCtxW(&ctx) {
            let mut cookie = 0usize;
            let _ = ActivateActCtx(h, &mut cookie);
        }
    }
}

/// Tray tooltip: a config.toml problem, if any, on its own first line (it would otherwise be
/// hidden behind the ever-changing status), then the status.
fn tray_tip() -> String {
    let sh = shared();
    tip_text(sh.config.problem.as_deref(), &sh.status())
}

fn tip_text(problem: Option<&str>, status: &str) -> String {
    match problem {
        Some(p) => format!("Bulbasaur ⚠ {p}\n{status}"),
        None => format!("Bulbasaur — {status}"),
    }
}

fn tray_data(hwnd: HWND, tip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    for (i, c) in tip.encode_utf16().take(nid.szTip.len() - 1).enumerate() {
        nid.szTip[i] = c;
    }
    nid
}

fn tray_add(hwnd: HWND) {
    let Some(icon) = with(|u| u.tray_icon) else { return };
    let mut nid = tray_data(hwnd, &tray_tip());
    nid.uFlags |= NIF_ICON | NIF_MESSAGE;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = icon;
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn tray_update(hwnd: HWND) {
    let nid = tray_data(hwnd, &tray_tip());
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn tray_remove(hwnd: HWND) {
    let nid = tray_data(hwnd, "");
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let hk = wide(&format!("Search\t{}", shared().config.hotkey));
        let st = wide(&shared().status());
        let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, PCWSTR(hk.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(st.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_REBUILD, w!("Rebuild index"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_CONFIG, w!("Open settings folder"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Exit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, None);
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

fn relayout(hwnd: HWND) {
    let Some((x, y, w, h, edit, er)) = with(|u| {
        let rows = u.rows_shown() as i32;
        let w = u.px(WIDTH);
        let h = u.px(HEADER) + if rows > 0 { rows * u.px(ROW) + 2 * u.px(PAD) } else { 0 };
        let ww = u.work.right - u.work.left;
        let wh = u.work.bottom - u.work.top;
        let x = u.work.left + (ww - w) / 2;
        let y = u.work.top + wh * 22 / 100;
        let eh = u.px(32);
        let er = RECT { left: u.px(54), top: (u.px(HEADER) - eh) / 2, right: w - u.px(130), bottom: eh };
        (x, y, w, h, u.edit, er)
    }) else {
        return;
    };
    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
        let _ = SetWindowPos(edit, HWND::default(), er.left, er.top, er.right - er.left, er.bottom, SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn show(hwnd: HWND) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let Some(edit) = with(|u| {
            u.work = mi.rcWork;
            if u.dpi != dx {
                u.set_dpi(dx);
                u.clear_icons();
            }
            u.visible = true;
            u.edit
        }) else {
            return;
        };
        relayout(hwnd);
        let fg = GetForegroundWindow();
        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        crate::gameboost::set_prev_foreground(fg_pid);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(edit);
        SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
        apps::refresh_async(Duration::from_secs(600));
        let text = get_text(edit);
        if !text.trim().is_empty() {
            search::submit(text);
        }
    }
}

fn hide(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    with(|u| u.visible = false);
}

fn toggle(hwnd: HWND) {
    let visible = with(|u| u.visible).unwrap_or(false);
    let fg = unsafe { GetForegroundWindow() } == hwnd;
    if visible && fg {
        hide(hwnd);
    } else {
        show(hwnd);
    }
}

fn quit(hwnd: HWND) {
    tray_remove(hwnd);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

fn activate(hwnd: HWND, reveal: bool) {
    let Some(Some(hit)) = with(|u| u.hits.get(u.sel).cloned()) else { return };
    if let Some(v) = hit.target.strip_prefix("calc:") {
        shell::copy_text(hwnd, v);
        hide(hwnd);
        return;
    }
    if let Some(id) = hit.target.strip_prefix("cmd:") {
        hide(hwnd);
        if syscmd::run(id, hwnd) {
            shared().history.lock().unwrap().record(&hit.key);
            std::thread::spawn(|| shared().history.lock().unwrap().save());
        }
        return;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if let Some(url) = hit.target.strip_prefix("web:") {
        shell::open(url);
        hide(hwnd);
        return;
    }
    let ok = match (&hit.path, reveal) {
        (Some(p), true) => shell::reveal(p),
        _ => match hit.target.strip_prefix("set:") {
            Some(cmd) => crate::settings::open(cmd),
            None => shell::open(&hit.target),
        },
    };
    hide(hwnd);
    if ok {
        shared().history.lock().unwrap().record(&hit.key);
        std::thread::spawn(|| shared().history.lock().unwrap().save());
    }
}

/// Ctrl+Shift+Enter: open the selected folder (or a file's folder) in VS Code.
fn open_in_vscode(hwnd: HWND) {
    let Some(Some(hit)) = with(|u| u.hits.get(u.sel).cloned()) else { return };
    // Only real files/folders (not apps, calculator or commands).
    let Some(path) = hit.path.as_deref().filter(|_| !hit.key.starts_with("app:")) else { return };
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let ok = shell::open_in_vscode(path, hit.icon == "folder");
    hide(hwnd);
    if ok {
        shared().history.lock().unwrap().record(&hit.key);
        std::thread::spawn(|| shared().history.lock().unwrap().save());
    }
}

fn move_sel(hwnd: HWND, d: i32) {
    with(|u| {
        if u.hits.is_empty() {
            return;
        }
        let n = u.hits.len() as i32;
        let s = (u.sel as i32 + d).clamp(0, n - 1) as usize;
        u.sel = s;
        let rows = u.rows_shown();
        if s < u.top {
            u.top = s;
        } else if s >= u.top + rows {
            u.top = s + 1 - rows;
        }
    });
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn edit_sel(edit: HWND) -> (u32, u32) {
    let (mut s, mut e) = (0u32, 0u32);
    unsafe {
        SendMessageW(edit, EM_GETSEL, WPARAM(&mut s as *mut u32 as usize), LPARAM(&mut e as *mut u32 as isize));
    }
    (s, e)
}

fn delete_word(edit: HWND) {
    let (s, e) = edit_sel(edit);
    let empty = wide("");
    unsafe {
        if s == e {
            let text: Vec<u16> = get_text(edit).encode_utf16().collect();
            let mut k = (s as usize).min(text.len());
            while k > 0 && text[k - 1] == b' ' as u16 {
                k -= 1;
            }
            while k > 0 && text[k - 1] != b' ' as u16 && text[k - 1] != b'\\' as u16 {
                k -= 1;
            }
            SendMessageW(edit, EM_SETSEL, WPARAM(k), LPARAM(s as isize));
        }
        SendMessageW(edit, EM_REPLACESEL, WPARAM(1), LPARAM(empty.as_ptr() as isize));
    }
}

/// Keyboard shortcuts in the search box. Returns true if the key was handled.
fn handle_key(msg: &MSG) -> bool {
    let Some((edit, hwnd, rows)) = with(|u| (u.edit, u.hwnd, u.rows_cfg as i32)) else { return false };
    if msg.hwnd != edit || msg.message != WM_KEYDOWN {
        return false;
    }
    let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
    let ctrl = ctrl_down();
    match vk {
        VK_ESCAPE => hide(hwnd),
        VK_DOWN => move_sel(hwnd, 1),
        VK_UP => move_sel(hwnd, -1),
        VK_NEXT => move_sel(hwnd, rows),
        VK_PRIOR => move_sel(hwnd, -rows),
        VK_RETURN if ctrl && unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0 => open_in_vscode(hwnd),
        VK_RETURN => activate(hwnd, ctrl),
        VK_BACK if ctrl => delete_word(edit),
        _ if ctrl && vk.0 == b'A' as u16 => unsafe {
            SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
        },
        _ if ctrl && vk.0 == b'O' as u16 => activate(hwnd, true),
        _ if ctrl && vk.0 == b'C' as u16 => {
            let (s, e) = edit_sel(edit);
            if s != e {
                return false; // let the edit box copy its selected text
            }
            if let Some(Some(hit)) = with(|u| u.hits.get(u.sel).cloned()) {
                let t = hit
                    .target
                    .strip_prefix("calc:")
                    .or(hit.target.strip_prefix("set:"))
                    .or(hit.target.strip_prefix("web:"))
                    .unwrap_or(&hit.target);
                shell::copy_text(hwnd, hit.path.as_deref().unwrap_or(t));
            }
        }
        _ => return false,
    }
    true
}

fn on_text_changed(hwnd: HWND) {
    let Some(edit) = with(|u| u.edit) else { return };
    let text = get_text(edit);
    let empty = text.trim().is_empty();
    with(|u| {
        u.query_empty = empty;
        if empty {
            u.hits.clear();
            u.sel = 0;
            u.top = 0;
        }
    });
    search::submit(text);
    if empty {
        relayout(hwnd);
    }
}

fn on_results(hwnd: HWND) {
    let sh = shared();
    let r = sh.results.lock().unwrap().take();
    let Some((g, hits)) = r else { return };
    if g != sh.gen.load(Ordering::SeqCst) {
        return;
    }
    with(|u| {
        if u.query_empty {
            return;
        }
        u.hits = hits;
        u.sel = 0;
        u.top = 0;
    });
    relayout(hwnd);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if matches!(wp.0 as i32, hotkey::BRIGHT_DOWN_ID | hotkey::BRIGHT_UP_ID) => {
            let step = shared().config.brightness_step.clamp(1, 100) as i32;
            brightness::nudge(if wp.0 as i32 == hotkey::BRIGHT_UP_ID { step } else { -step });
            LRESULT(0)
        }
        WM_HOTKEY if wp.0 as i32 == hotkey::FIREFOX_ID => {
            crate::firefox::open(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == crate::firefox::TIMER => {
            crate::firefox::stop(hwnd);
            LRESULT(0)
        }
        WM_HOTKEY | WM_APP_TOGGLE => {
            toggle(hwnd);
            LRESULT(0)
        }
        WM_APP_BRIGHTNESS => {
            let pct = (wp.0 != brightness::UNSUPPORTED).then_some(wp.0 as u32);
            osd::show(pct, lp.0);
            LRESULT(0)
        }
        WM_APP_BOOST => {
            if let Some(text) = crate::gameboost::take_result() {
                osd::show_text(crate::gameboost::GLYPH, &text);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            brightness::invalidate();
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_APP_HIDE => {
            if GetForegroundWindow() != hwnd {
                hide(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let _ = PostMessageW(hwnd, WM_APP_HIDE, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wp.0 & 0xFFFF;
            let code = ((wp.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_EDIT if code == EN_CHANGE => on_text_changed(hwnd),
                CMD_SHOW => show(hwnd),
                CMD_REBUILD => shared().request_rescan(),
                CMD_CONFIG => {
                    shell::open(&data_dir().to_string_lossy());
                }
                CMD_EXIT => quit(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_RESULTS => {
            on_results(hwnd);
            LRESULT(0)
        }
        WM_APP_REFRESH => {
            if let Some((true, edit)) = with(|u| (u.visible, u.edit)) {
                let t = get_text(edit);
                if !t.trim().is_empty() {
                    search::submit(t);
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_APP_STATUS => {
            tray_update(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_APP_TRAY => {
            match (lp.0 & 0xFFFF) as u32 {
                WM_LBUTTONUP => show(hwnd),
                WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_QUIT => {
            quit(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            if with(|u| u.paint()).is_none() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wp.0 as *mut c_void);
            match with(|u| {
                SetTextColor(hdc, u.theme.text);
                SetBkColor(hdc, u.theme.bg);
                u.bg_brush
            }) {
                Some(br) => LRESULT(br.0 as isize),
                None => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_MOUSEMOVE => {
            let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            let changed = with(|u| {
                if u.last_mouse == (x, y) {
                    return false;
                }
                u.last_mouse = (x, y);
                match u.row_at(y) {
                    Some(i) if i != u.sel => {
                        u.sel = i;
                        true
                    }
                    _ => false,
                }
            });
            if changed == Some(true) {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let y = (lp.0 >> 16) as i16 as i32;
            if let Some(Some(i)) = with(|u| u.row_at(y)) {
                with(|u| u.sel = i);
                activate(hwnd, ctrl_down());
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as i32;
            with(|u| {
                let rows = u.rows_shown();
                let max_top = u.hits.len().saturating_sub(rows);
                u.top = if delta > 0 { u.top.saturating_sub(3) } else { (u.top + 3).min(max_top) };
            });
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            with(|u| u.set_theme());
            let _ = InvalidateRect(hwnd, None, true);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m != 0 && m == crate::firefox::shell_msg() => {
            crate::firefox::on_shell(hwnd, wp, lp);
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            tray_add(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn create() -> HWND {
    unsafe {
        enable_visual_styles();
        let hinst: HINSTANCE = GetModuleHandleW(PCWSTR::null()).unwrap_or_default().into();
        let big = make_icon(GetSystemMetrics(SM_CXICON));
        let small = make_icon(GetSystemMetrics(SM_CXSMICON));
        let cls = wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            hIcon: big,
            hIconSm: small,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PCWSTR(cls.as_ptr()),
            w!("Bulbasaur"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            100,
            100,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        )
        .expect("create main window");
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            10,
            10,
            hwnd,
            HMENU(ID_EDIT as *mut c_void),
            hinst,
            None,
        )
        .expect("create edit box");
        let cue = wide("Search apps and files");
        SendMessageW(edit, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const c_void,
            std::mem::size_of_val(&pref) as u32,
        );
        let tc = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR_CREATED.store(tc, Ordering::Relaxed);
        // Let a non-elevated second instance / Explorer talk to us when we run elevated.
        for m in [WM_APP_TOGGLE, WM_APP_QUIT, WM_APP_TRAY, tc] {
            let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
        }

        let mut ui = Ui {
            hwnd,
            edit,
            dpi: 0,
            f_edit: HFONT::default(),
            f_name: HFONT::default(),
            f_path: HFONT::default(),
            f_glyph: HFONT::default(),
            f_icon: HFONT::default(),
            theme: Theme { bg: rgb(0, 0, 0), text: rgb(0, 0, 0), dim: rgb(0, 0, 0), sel: rgb(0, 0, 0), sep: rgb(0, 0, 0) },
            bg_brush: HBRUSH::default(),
            hits: Vec::new(),
            sel: 0,
            top: 0,
            icons: HashMap::new(),
            visible: false,
            query_empty: true,
            work: RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
            tray_icon: small,
            last_mouse: (-1, -1),
            rows_cfg: shared().config.visible_rows,
        };
        ui.set_theme();
        ui.set_dpi(GetDpiForWindow(hwnd));
        UI.with(|c| *c.borrow_mut() = Some(ui));
        shared().hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
        tray_add(hwnd);
        hwnd
    }
}

pub fn run_loop() {
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN && handle_key(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub fn show_with_text(hwnd: HWND, text: &str) {
    show(hwnd);
    if let Some(edit) = with(|u| u.edit) {
        let w = wide(text);
        unsafe {
            let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
            let n = text.encode_utf16().count();
            SendMessageW(edit, EM_SETSEL, WPARAM(n), LPARAM(n as isize));
        }
    }
}

/// Tell an already running instance to show/toggle (we are the second instance).
pub fn signal_existing(msg: u32) {
    unsafe {
        let cls = wide(CLASS_NAME);
        if let Ok(h) = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
            let _ = PostMessageW(h, msg, WPARAM(0), LPARAM(0));
        }
    }
}
