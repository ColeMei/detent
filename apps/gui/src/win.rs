//! Win32 pieces Slint doesn't cover: where the windows go, tool-window and no-activate styles,
//! DWM corners, foreground, and the Windows theme and accent color (spec §4, §8, §9).
#![allow(unsafe_code)] // Win32 and WinRT calls on window handles this process owns.

use md_protocol::ScreenRect;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IsIconic,
    IsWindowVisible, LWA_ALPHA, SW_HIDE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};

/// The window's HWND once winit created it (after the event loop first ran for it).
pub fn hwnd_of(w: &slint::Window) -> Option<isize> {
    w.with_winit_window(|w| match w.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
        _ => None,
    })
    .flatten()
}

fn h(hwnd: isize) -> HWND {
    HWND(hwnd as *mut _)
}

/// Client-area rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

struct Monitor {
    full: RECT,
    work: RECT,
    scale: f32,
}

fn monitor_at(p: POINT) -> Monitor {
    // SAFETY: plain queries into local buffers.
    unsafe {
        let m = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Monitor { full: mi.rcMonitor, work: mi.rcWork, scale: dx as f32 / 96.0 }
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    // SAFETY: writes the cursor position into a local.
    let _ = unsafe { GetCursorPos(&mut p) };
    p
}

fn px(v: f32, scale: f32) -> i32 {
    (v * scale).round() as i32
}

/// The panel: `w` by `h` logical px, 12 from the right edge of the work area and 12 above the
/// taskbar, on the monitor under the cursor (a tray click).
pub fn panel_placement(w: f32, hgt: f32) -> Placement {
    let m = monitor_at(cursor());
    let (w, hgt, gap) = (px(w, m.scale), px(hgt, m.scale), px(12.0, m.scale));
    Placement { x: m.work.right - gap - w, y: m.work.bottom - gap - hgt, w, h: hgt }
}

/// The readout: centered above the tray icon, 10 above the taskbar, at least 12 from the
/// screen edges. Without an anchor, bottom right like the panel.
pub fn readout_placement(anchor: Option<ScreenRect>, w: f32, hgt: f32) -> Placement {
    let Some(a) = anchor else { return panel_placement(w, hgt) };
    let m = monitor_at(POINT { x: (a.left + a.right) / 2, y: (a.top + a.bottom) / 2 });
    let (w, hgt, edge, gap) = (px(w, m.scale), px(hgt, m.scale), px(12.0, m.scale), px(10.0, m.scale));
    let x = ((a.left + a.right) / 2 - w / 2).clamp(m.full.left + edge, m.full.right - edge - w);
    let y = (a.top.min(m.work.bottom) - gap - hgt).clamp(m.full.top + edge, m.full.bottom - edge - hgt);
    Placement { x, y, w, h: hgt }
}

/// A normal window (Settings, setup): centered in the work area of the monitor under the
/// cursor.
pub fn center_placement(w: f32, hgt: f32) -> Placement {
    let m = monitor_at(cursor());
    let (w, hgt) = (px(w, m.scale), px(hgt, m.scale));
    let x = (m.work.left + m.work.right - w) / 2;
    let y = ((m.work.top + m.work.bottom - hgt) / 2).max(m.work.top + px(32.0, m.scale));
    Placement { x, y, w, h: hgt }
}

/// Moves a normal window's client area to `p.x`, `p.y` (its size stays), not topmost.
pub fn move_normal(hwnd: isize, p: Placement) {
    let hw = h(hwnd);
    let (l, t, _, _) = margins(hw);
    // SAFETY: our own window.
    unsafe {
        let _ = SetWindowPos(hw, None, p.x - l, p.y - t, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Shows a normal window in front: restores it if minimized, then takes the foreground.
pub fn bring_up(hwnd: isize) {
    // SAFETY: our own window.
    unsafe {
        if IsIconic(h(hwnd)).as_bool() {
            let _ = ShowWindow(h(hwnd), SW_RESTORE);
        }
    }
    foreground(hwnd);
}

/// Non-client margins (left, top, right, bottom) between the window and its client area.
fn margins(hwnd: HWND) -> (i32, i32, i32, i32) {
    let (mut wr, mut cr, mut o) = (RECT::default(), RECT::default(), POINT::default());
    // SAFETY: queries on our own window into locals.
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
        let _ = GetClientRect(hwnd, &mut cr);
        let _ = ClientToScreen(hwnd, &mut o);
    }
    (o.x - wr.left, o.y - wr.top, wr.right - (o.x + cr.right), wr.bottom - (o.y + cr.bottom))
}

/// Moves the client area to `p`, topmost, without activating; `show` also makes it visible.
pub fn place(hwnd: isize, p: Placement, show: bool) {
    let hw = h(hwnd);
    let flags = SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { Default::default() };
    // Twice: crossing to a monitor with another scale resizes the window in between.
    for _ in 0..2 {
        let (l, t, r, b) = margins(hw);
        // SAFETY: our own window.
        unsafe {
            let _ = SetWindowPos(hw, Some(HWND_TOPMOST), p.x - l, p.y - t, p.w + l + r, p.h + t + b, flags);
        }
        let (mut cr, mut o) = (RECT::default(), POINT::default());
        // SAFETY: as above.
        unsafe {
            let _ = GetClientRect(hw, &mut cr);
            let _ = ClientToScreen(hw, &mut o);
        }
        if (o.x, o.y, cr.right, cr.bottom) == (p.x, p.y, p.w, p.h) {
            break;
        }
    }
}

pub fn hide(hwnd: isize) {
    // SAFETY: our own window.
    unsafe {
        let _ = ShowWindow(h(hwnd), SW_HIDE);
    }
}

pub fn is_visible(hwnd: isize) -> bool {
    // SAFETY: our own window.
    unsafe { IsWindowVisible(h(hwnd)).as_bool() }
}

pub fn foreground(hwnd: isize) {
    // SAFETY: our own window; needs the right the agent passed on (AllowSetForegroundWindow).
    unsafe {
        let _ = SetForegroundWindow(h(hwnd));
    }
}

/// Not in Alt+Tab or the taskbar; with `no_activate`, clicks never take focus (the readout).
pub fn tool_window(hwnd: isize, no_activate: bool) {
    let hw = h(hwnd);
    // SAFETY: style bits on our own window.
    unsafe {
        let mut ex = GetWindowLongPtrW(hw, GWL_EXSTYLE);
        ex |= WS_EX_TOOLWINDOW.0 as isize;
        ex &= !(WS_EX_APPWINDOW.0 as isize);
        if no_activate {
            ex |= WS_EX_NOACTIVATE.0 as isize;
        }
        SetWindowLongPtrW(hw, GWL_EXSTYLE, ex);
        let _ = SetWindowPos(
            hw,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// See-through by `alpha` (255 = opaque), text included. The software renderer can't draw an
/// acrylic backdrop, so this is the transparency there is (layered window, whole-window alpha).
pub fn opacity(hwnd: isize, alpha: u8) {
    let hw = h(hwnd);
    // SAFETY: style bits and layered attributes on our own window.
    unsafe {
        let ex = GetWindowLongPtrW(hw, GWL_EXSTYLE) | WS_EX_LAYERED.0 as isize;
        SetWindowLongPtrW(hw, GWL_EXSTYLE, ex);
        let _ = SetLayeredWindowAttributes(hw, COLORREF(0), alpha, LWA_ALPHA);
    }
}

fn dwm_set<T>(hwnd: isize, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, v: &T) {
    // SAFETY: `v` lives for the call and its size is passed along.
    unsafe {
        let _ = DwmSetWindowAttribute(h(hwnd), attr, v as *const T as *const _, size_of::<T>() as u32);
    }
}

/// Windows 11 rounded corners and shadow (Slint's software renderer has no shadows), no DWM
/// show/hide transition (spec §3: values change in one step), and a frame for the theme.
pub fn frame(hwnd: isize, dark: bool) {
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
    dwm_set(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &1i32);
    dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &i32::from(dark));
}

// ---------------------------------------------------------------------------------------------
// Theme and accent (spec §4)

use windows::Foundation::TypedEventHandler;
use windows::UI::ViewManagement::{AccessibilitySettings, UIColorType, UISettings};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW,
    COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
};

/// A Windows contrast theme's system colors (spec §4: they replace the tokens).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contrast {
    pub window: [u8; 3],
    pub window_text: [u8; 3],
    pub button: [u8; 3],
    pub highlight: [u8; 3],
    pub highlight_text: [u8; 3],
    pub gray_text: [u8; 3],
    pub link: [u8; 3],
}

fn sys_color(i: SYS_COLOR_INDEX) -> [u8; 3] {
    // SAFETY: a plain query.
    let c = unsafe { GetSysColor(i) };
    [(c & 0xff) as u8, ((c >> 8) & 0xff) as u8, ((c >> 16) & 0xff) as u8]
}

/// What Windows says about colors right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemColors {
    pub apps_dark: bool,
    /// `AccentDark1`, for light mode.
    pub accent_for_light: Option<[u8; 3]>,
    /// `AccentLight2`, for dark mode.
    pub accent_for_dark: Option<[u8; 3]>,
    /// Set while a contrast theme is on.
    pub contrast: Option<Contrast>,
}

/// Keeps the UISettings and AccessibilitySettings objects (and their change subscriptions)
/// alive.
#[derive(Debug)]
pub struct ColorWatch {
    settings: Option<UISettings>,
    access: Option<AccessibilitySettings>,
}

impl ColorWatch {
    /// `changed` runs on a background thread whenever the theme or accent changes.
    pub fn start(changed: impl Fn() + Send + Sync + 'static) -> ColorWatch {
        let changed = std::sync::Arc::new(changed);
        let settings = UISettings::new().ok();
        if let Some(s) = &settings {
            let f = changed.clone();
            let _ = s.ColorValuesChanged(&TypedEventHandler::new(move |_, _| {
                f();
                Ok(())
            }));
        }
        let access = AccessibilitySettings::new().ok();
        if let Some(a) = &access {
            let _ = a.HighContrastChanged(&TypedEventHandler::new(move |_, _| {
                changed();
                Ok(())
            }));
        }
        ColorWatch { settings, access }
    }

    pub fn read(&self) -> SystemColors {
        let get = |t: UIColorType| {
            self.settings.as_ref().and_then(|s| s.GetColorValue(t).ok()).map(|c| [c.R, c.G, c.B])
        };
        // Windows' own rule: a dark background means dark mode.
        let apps_dark = get(UIColorType::Background).is_some_and(|c| c[0] < 128);
        SystemColors {
            apps_dark,
            accent_for_light: get(UIColorType::AccentDark1),
            accent_for_dark: get(UIColorType::AccentLight2),
            contrast: self.access.as_ref().and_then(|a| a.HighContrast().ok()).unwrap_or(false).then(|| {
                Contrast {
                    window: sys_color(COLOR_WINDOW),
                    window_text: sys_color(COLOR_WINDOWTEXT),
                    button: sys_color(COLOR_BTNFACE),
                    highlight: sys_color(COLOR_HIGHLIGHT),
                    highlight_text: sys_color(COLOR_HIGHLIGHTTEXT),
                    gray_text: sys_color(COLOR_GRAYTEXT),
                    link: sys_color(COLOR_HOTLIGHT),
                }
            }),
        }
    }
}

/// Lets any process bring a window to the front once, passing on this process's right (the
/// `--start` launcher run from the Start menu has it; the panel is in another process).
pub fn allow_any_foreground() {
    // SAFETY: no pointers; failure only means the panel opens without focus.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX) };
}
