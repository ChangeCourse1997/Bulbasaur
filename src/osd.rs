//! Small overlay shown at the bottom of a monitor (plain GDI, never activated): brightness
//! level, or a one-line message such as the Game boost result.

use std::cell::RefCell;
use std::ffi::c_void;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, FillRect, GetMonitorInfoW, GetStockObject, RoundRect, SelectObject,
    SetBkMode, SetTextColor, DT_CENTER, DT_END_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HFONT, HMONITOR,
    MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, NULL_PEN, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ui::{draw_text, font, rgb, system_dark};
use crate::util::wide;

const CLASS: &str = "BulbasaurOsd";
const TIMER: usize = 1;
const SHOW_MS: u32 = 1200;
const TEXT_SHOW_MS: u32 = 3000;
// Layout in 96-DPI pixels.
const W: i32 = 240;
const MAX_W: i32 = 640;
const H: i32 = 48;
const BOTTOM_GAP: i32 = 72;

enum Content {
    /// Brightness percent.
    Pct(u32),
    /// The monitor doesn't answer DDC/CI.
    NoDdc,
    /// Glyph and message.
    Text(&'static str, String),
}

struct Osd {
    hwnd: HWND,
    dpi: u32,
    f_text: HFONT,
    f_glyph: HFONT,
    content: Content,
    dark: bool,
    accent: COLORREF,
}

thread_local! {
    static OSD: RefCell<Option<Osd>> = const { RefCell::new(None) };
}

impl Osd {
    fn px(&self, v: i32) -> i32 {
        (v as i64 * self.dpi as i64 / 96) as i32
    }

    fn set_dpi(&mut self, dpi: u32) {
        let dpi = dpi.max(96);
        if dpi == self.dpi && !self.f_text.is_invalid() {
            return;
        }
        self.dpi = dpi;
        unsafe {
            for f in [self.f_text, self.f_glyph] {
                if !f.is_invalid() {
                    let _ = DeleteObject(f);
                }
            }
        }
        self.f_text = font(-self.px(14), 600, "Segoe UI");
        self.f_glyph = font(-self.px(18), 400, "Segoe Fluent Icons");
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let (w, h) = (rc.right, rc.bottom);
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = SelectObject(mem, bmp);

            let (bg, text, track) = if self.dark {
                (rgb(44, 44, 44), rgb(243, 243, 243), rgb(90, 90, 90))
            } else {
                (rgb(249, 249, 249), rgb(26, 26, 26), rgb(200, 200, 200))
            };
            let bgb = CreateSolidBrush(bg);
            FillRect(mem, &rc, bgb);
            let _ = DeleteObject(bgb);
            SetBkMode(mem, TRANSPARENT);
            SetTextColor(mem, text);

            let pad = self.px(16);
            let old_font = SelectObject(mem, self.f_glyph);
            let mut gr = RECT { left: pad, top: 0, right: pad + self.px(22), bottom: h };
            let glyph = match &self.content {
                Content::Text(g, _) => g,
                _ => "\u{E706}",
            };
            draw_text(mem, glyph, &mut gr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(mem, self.f_text);

            let bar_l = gr.right + self.px(14);
            match &self.content {
                &Content::Pct(pct) => {
                    let num_w = self.px(34);
                    let bar_r = w - pad - num_w - self.px(10);
                    let bh = self.px(4);
                    let by = (h - bh) / 2;
                    let old_pen = SelectObject(mem, GetStockObject(NULL_PEN));
                    let tb = CreateSolidBrush(track);
                    let old_brush = SelectObject(mem, tb);
                    let _ = RoundRect(mem, bar_l, by, bar_r, by + bh + 1, bh, bh);
                    let ab = CreateSolidBrush(self.accent);
                    SelectObject(mem, ab);
                    let fill_r = bar_l + ((bar_r - bar_l) as i64 * pct as i64 / 100) as i32;
                    if fill_r > bar_l {
                        let _ = RoundRect(mem, bar_l, by, fill_r.max(bar_l + bh), by + bh + 1, bh, bh);
                    }
                    SelectObject(mem, old_brush);
                    SelectObject(mem, old_pen);
                    let _ = DeleteObject(tb);
                    let _ = DeleteObject(ab);
                    let mut nr = RECT { left: w - pad - num_w, top: 0, right: w - pad, bottom: h };
                    draw_text(mem, &pct.to_string(), &mut nr, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
                }
                Content::NoDdc => {
                    let mut tr = RECT { left: bar_l, top: 0, right: w - pad, bottom: h };
                    draw_text(mem, "No DDC/CI on this monitor", &mut tr, DT_VCENTER | DT_SINGLELINE);
                }
                Content::Text(_, t) => {
                    let mut tr = RECT { left: bar_l, top: 0, right: w - pad, bottom: h };
                    draw_text(mem, t, &mut tr, DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                }
            }
            SelectObject(mem, old_font);

            let _ = BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mem);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }
}

fn accent() -> COLORREF {
    let mut v: u32 = 0;
    let mut sz = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\DWM"),
            w!("AccentColor"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut c_void),
            Some(&mut sz),
        )
    };
    // Stored as 0xAABBGGRR, i.e. a COLORREF plus alpha.
    if r.is_ok() { COLORREF(v & 0x00FF_FFFF) } else { rgb(0, 120, 212) }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let done = OSD.with(|c| match c.try_borrow() {
                Ok(g) => g.as_ref().map(|o| o.paint()).is_some(),
                Err(_) => false,
            });
            if done { LRESULT(0) } else { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DPICHANGED => LRESULT(0), // we size ourselves in show()
        WM_TIMER if wp.0 == TIMER => {
            let _ = KillTimer(hwnd, TIMER);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn create() -> Option<Osd> {
    unsafe {
        let hinst = GetModuleHandleW(PCWSTR::null()).ok()?;
        let cls = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            PCWSTR(cls.as_ptr()),
            w!("Brightness"),
            WS_POPUP,
            0,
            0,
            W,
            H,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        )
        .ok()?;
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const c_void,
            std::mem::size_of_val(&pref) as u32,
        );
        Some(Osd {
            hwnd,
            dpi: 0,
            f_text: HFONT::default(),
            f_glyph: HFONT::default(),
            content: Content::NoDdc,
            dark: false,
            accent: rgb(0, 120, 212),
        })
    }
}

/// Show the overlay on monitor `hmon` with `pct` (None = monitor has no DDC/CI).
pub fn show(pct: Option<u32>, hmon: isize) {
    let content = match pct {
        Some(p) => Content::Pct(p),
        None => Content::NoDdc,
    };
    display(content, hmon, W, SHOW_MS);
}

/// Show a one-line message on the monitor of the foreground window (e.g. the game).
pub fn show_text(glyph: &'static str, text: &str) {
    let hmon = unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) };
    // Rough width at 96 DPI: icon and padding plus ~7.5 px per character of 14 px Segoe UI.
    let w = (78 + text.chars().count() as i32 * 15 / 2).clamp(W, MAX_W);
    display(Content::Text(glyph, text.to_string()), hmon.0 as isize, w, TEXT_SHOW_MS);
}

fn display(content: Content, hmon: isize, width: i32, ms: u32) {
    OSD.with(|c| {
        let Ok(mut g) = c.try_borrow_mut() else { return };
        if g.is_none() {
            *g = create();
        }
        let Some(o) = g.as_mut() else { return };
        unsafe {
            let hm = HMONITOR(hmon as *mut c_void);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(hm, &mut mi).as_bool() {
                return;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            o.set_dpi(dx);
            o.content = content;
            o.dark = system_dark();
            o.accent = accent();
            let b = BOOL::from(o.dark);
            let _ = DwmSetWindowAttribute(
                o.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &b as *const BOOL as *const c_void,
                4,
            );
            let wa = mi.rcWork;
            let (w, h) = (o.px(width), o.px(H));
            let x = wa.left + (wa.right - wa.left - w) / 2;
            let y = wa.bottom - o.px(BOTTOM_GAP) - h;
            let _ = SetWindowPos(o.hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(o.hwnd, None, false);
            SetTimer(o.hwnd, TIMER, ms, None);
        }
    });
}
