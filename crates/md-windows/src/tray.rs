//! Notification-area icon (ADR 0011, design spec § 6–7): `Shell_NotifyIcon` on a hidden window,
//! on its own thread with a Win32 message loop. A thin front end: it shows the design's icon
//! for a state, a tooltip and the menu, and reports clicks, menu choices, mouse-wheel turns
//! and presses over the icon and opt-in global shortcuts as [`TrayAction`]s. It holds no speaker logic.
//!
//! - Icons come from `design/icons/tray` (embedded at build time), in the variant for the
//!   taskbar's own theme (`SystemUsesLightTheme`), at the small-icon size for the system DPI.
//! - `Shell_NotifyIcon` reports no wheel events. Like EarTrumpet, the icon listens to raw mouse
//!   input only while the pointer is over it (from its first `WM_MOUSEMOVE` until the pointer
//!   leaves `Shell_NotifyIconGetRect`), so the agent doesn't wake on every mouse move.
//! - Re-registers after an Explorer restart (`TaskbarCreated`).

use md_protocol::ScreenRect;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetSystemMetricsForDpi,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK,
    RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
    Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH: u32 = WM_APP + 2;
const WM_CONFIGURE: u32 = WM_APP + 3;
const ICON_ID: u32 = 1;
const RI_MOUSE_MIDDLE_DOWN: u16 = 0x0010;
const RI_MOUSE_MIDDLE_UP: u16 = 0x0020;
const RI_MOUSE_WHEEL: u16 = 0x0400;
const WHEEL_DELTA: i32 = 120;
/// Pressing the wheel easily turns it a little: turns this soon after a press don't count.
const QUIET_AFTER_PRESS: Duration = Duration::from_millis(200);

const MENU_OPEN: usize = 1;
const MENU_RELEASE_30M: usize = 2;
const MENU_RELEASE_1H: usize = 3;
const MENU_RELEASE_OPEN: usize = 4;
const MENU_RESUME: usize = 5;
const MENU_SETTINGS: usize = 6;
const MENU_QUIT: usize = 7;
/// Speaker lines: `MENU_PICK + index into TrayStatus::choices`.
const MENU_PICK: usize = 100;
const HOTKEY_LOUDER: i32 = 1;
const HOTKEY_QUIETER: i32 = 2;

/// What the user asked for through the icon or a shortcut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    /// Left click or "Open": show the panel.
    Open,
    Settings,
    /// Release for the Marshall app, for a while or until resumed.
    Release(Option<Duration>),
    Resume,
    Quit,
    /// Wheel clicks over the icon (up is positive), with the icon's screen rectangle.
    Wheel {
        steps: i32,
        anchor: Option<ScreenRect>,
    },
    /// The wheel was pressed over the icon: pick the next speaker.
    Next {
        anchor: Option<ScreenRect>,
    },
    /// A global shortcut: +1 (louder) or −1 (quieter).
    Shortcut {
        steps: i32,
    },
    /// A speaker line in the menu: pick that speaker (its key) for the panel, wheel and
    /// shortcuts.
    Pick(String),
}

/// One speaker line in the menu when there are several: clicking it picks that speaker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayChoice {
    pub line: String,
    /// Sent back in [`TrayAction::Pick`].
    pub key: String,
    /// The picked one gets the radio mark.
    pub picked: bool,
}

/// The design's tray icons (spec § 6). Levels are 0–31.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Icon {
    /// Held: solid knob, notch at the level.
    Connected(u8),
    /// Connecting or retrying: ring, notch at the level asked for or last known.
    Connecting(u8),
    /// Waiting, `in_use`: ring with a centre dot.
    InUse,
    /// Waiting, `not_seen`: broken ring.
    NotFound,
    /// Released (also: no speaker yet): empty ring.
    #[default]
    Released,
    /// The level as digits, while scrolling without the main app.
    Number(u8),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayStatus {
    pub icon: Icon,
    /// Up to 127 characters are shown.
    pub tooltip: String,
    /// First menu lines, disabled (no speaker, or just one). Ignored when `choices` is set.
    pub status_lines: Vec<String>,
    /// With several speakers: one line each, the picked one marked; clicking picks.
    pub choices: Vec<TrayChoice>,
    /// Offer "Resume control" instead of "Release for the Marshall app".
    pub released: bool,
    /// Offer release/resume at all.
    pub has_speakers: bool,
}

/// Options that follow the preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayConfig {
    /// Listen to the mouse wheel (turns and presses) over the icon.
    pub wheel: bool,
    pub louder: Option<Hotkey>,
    pub quieter: Option<Hotkey>,
}

/// A global shortcut: modifier flags (`MOD_*`) and a virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: u32,
    pub vk: u32,
}

impl Hotkey {
    /// Parses `ctrl+alt+up`-style text: modifiers `ctrl`, `alt`, `shift`, `win`, then one key:
    /// a letter, a digit, `f1`–`f24`, `up`, `down`, `left`, `right`, `pageup`, `pagedown`,
    /// `home`, `end`, `insert`, `delete`, `space`, `plus`, `minus`. At least one modifier.
    pub fn parse(text: &str) -> Result<Hotkey, String> {
        let mut modifiers = 0u32;
        let mut vk = None;
        for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            let m = match part.as_str() {
                "ctrl" | "control" => MOD_CONTROL.0,
                "alt" => MOD_ALT.0,
                "shift" => MOD_SHIFT.0,
                "win" | "windows" => MOD_WIN.0,
                _ => 0,
            };
            if m != 0 {
                modifiers |= m;
                continue;
            }
            if vk.is_some() {
                return Err(format!("{text:?}: only one key after the modifiers"));
            }
            vk = Some(key_code(&part).ok_or_else(|| format!("{text:?}: unknown key {part:?}"))?);
        }
        match vk {
            Some(vk) if modifiers != 0 => Ok(Hotkey { modifiers, vk }),
            Some(_) => Err(format!("{text:?}: add ctrl, alt, shift or win")),
            None => Err(format!("{text:?}: no key")),
        }
    }
}

fn key_code(k: &str) -> Option<u32> {
    let named = match k {
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "home" => 0x24,
        "end" => 0x23,
        "insert" => 0x2d,
        "delete" => 0x2e,
        "space" => 0x20,
        "plus" => 0xbb,
        "minus" => 0xbd,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    let b = k.as_bytes();
    match b {
        [c @ (b'a'..=b'z' | b'0'..=b'9')] => Some(u32::from(c.to_ascii_uppercase())),
        [b'f', ..] => k[1..].parse::<u32>().ok().filter(|n| (1..=24).contains(n)).map(|n| 0x6f + n),
        _ => None,
    }
}

// Generated by build.rs from design/icons/tray.
struct IconSet {
    connected: [&'static [u8]; 32],
    connecting: [&'static [u8]; 32],
    number: [&'static [u8]; 32],
    in_use: &'static [u8],
    not_found: &'static [u8],
    released: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/tray_icons.rs"));

fn ico_bytes(icon: Icon, light_taskbar: bool) -> &'static [u8] {
    let set = if light_taskbar { &LIGHT_TASKBAR } else { &DARK_TASKBAR };
    let level = |l: u8| usize::from(l.min(31));
    match icon {
        Icon::Connected(l) => set.connected[level(l)],
        Icon::Connecting(l) => set.connecting[level(l)],
        Icon::Number(l) => set.number[level(l)],
        Icon::InUse => set.in_use,
        Icon::NotFound => set.not_found,
        Icon::Released => set.released,
    }
}

/// The image in an `.ico` file closest to `size` (at least `size` if there is one):
/// `(offset, length, width)`.
fn pick_image(ico: &[u8], size: u32) -> Option<(usize, usize, u32)> {
    let count = usize::from(u16::from_le_bytes([*ico.get(4)?, *ico.get(5)?]));
    let entries = (0..count).filter_map(|i| {
        let e = ico.get(6 + i * 16..6 + i * 16 + 16)?;
        let w = if e[0] == 0 { 256 } else { u32::from(e[0]) };
        let len = u32::from_le_bytes(e[8..12].try_into().ok()?) as usize;
        let off = u32::from_le_bytes(e[12..16].try_into().ok()?) as usize;
        (off + len <= ico.len()).then_some((off, len, w))
    });
    entries.min_by_key(|&(_, _, w)| if w >= size { (0, w - size) } else { (1, size - w) })
}

struct Shared {
    actions: UnboundedSender<TrayAction>,
    status: TrayStatus,
    config: TrayConfig,
    /// Hotkeys actually registered (a combination may be taken by another app).
    registered: Vec<i32>,
    light_taskbar: bool,
    /// The icon shown, as a raw handle (HICON is not `Send`); destroyed when replaced.
    hicon: isize,
    /// Raw mouse input is on while the pointer is over the icon (its rectangle).
    hover: Option<RECT>,
    wheel: WheelInput,
}

/// What the wheel did over the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WheelMove {
    Turned(i32),
    Pressed,
}

/// Turns raw mouse records over the icon into wheel clicks and presses. Starts over when the
/// pointer leaves, so a press counts only if it starts and ends on the icon.
#[derive(Debug, Default)]
struct WheelInput {
    /// Deltas below one click (precision wheels, touchpads).
    rest: i32,
    down: bool,
    quiet_until: Option<Instant>,
}

impl WheelInput {
    fn feed(&mut self, flags: u16, delta: i16, now: Instant) -> Option<WheelMove> {
        if flags & RI_MOUSE_MIDDLE_DOWN != 0 {
            self.down = true;
            self.rest = 0;
        }
        if flags & RI_MOUSE_MIDDLE_UP != 0 && std::mem::take(&mut self.down) {
            self.quiet_until = Some(now + QUIET_AFTER_PRESS);
            return Some(WheelMove::Pressed);
        }
        let quiet = self.down || self.quiet_until.is_some_and(|t| now < t);
        if flags & RI_MOUSE_WHEEL == 0 || quiet {
            return None;
        }
        self.rest += i32::from(delta);
        let steps = self.rest / WHEEL_DELTA;
        self.rest -= steps * WHEEL_DELTA;
        (steps != 0).then_some(WheelMove::Turned(steps))
    }
}

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();
/// The `TaskbarCreated` message id (0 until registered).
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.get().expect("tray started").lock().unwrap_or_else(|e| e.into_inner())
}

/// Handle to the running tray thread. One per process.
#[derive(Debug)]
pub struct Tray {
    hwnd: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Tray {
    /// Starts the tray thread and shows the icon.
    pub fn start(
        actions: UnboundedSender<TrayAction>,
        status: TrayStatus,
        config: TrayConfig,
    ) -> io::Result<Tray> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<io::Result<isize>>();
        let thread = std::thread::Builder::new().name("tray".into()).spawn(move || {
            // SAFETY: plain Win32 calls; window and message loop all on this thread.
            unsafe {
                // Crisp icons at the system scale. Fails harmlessly if already set.
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
            // SAFETY: as above.
            let hwnd = match unsafe { create_window() } {
                Ok(h) => h,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            // SAFETY: registering a well-known message name has no preconditions.
            TASKBAR_CREATED.store(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }, Ordering::Relaxed);
            let shared = Shared {
                actions,
                status,
                config: TrayConfig::default(),
                registered: vec![],
                light_taskbar: light_taskbar(),
                hicon: 0,
                hover: None,
                wheel: WheelInput::default(),
            };
            if SHARED.set(Mutex::new(shared)).is_err() {
                let _ = ready_tx.send(Err(io::Error::other("tray already started")));
                return;
            }
            refresh_icon();
            notify(hwnd, NIM_ADD);
            apply_config(hwnd, config);
            let _ = ready_tx.send(Ok(hwnd.0 as isize));
            // SAFETY: standard message loop for windows owned by this thread.
            unsafe {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).into() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })?;
        let hwnd = ready_rx.recv().map_err(|_| io::Error::other("tray thread ended"))??;
        Ok(Tray { hwnd, thread: Some(thread) })
    }

    /// A cloneable handle for updating the icon from other tasks.
    pub fn handle(&self) -> TrayHandle {
        TrayHandle { hwnd: self.hwnd }
    }

    /// Removes the icon and ends the thread.
    pub fn close(mut self) {
        // SAFETY: as above; WM_CLOSE destroys the window, which removes the icon.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Updates a running [`Tray`]; harmless after it closed.
#[derive(Debug, Clone, Copy)]
pub struct TrayHandle {
    hwnd: isize,
}

impl TrayHandle {
    /// Shows a new state. Cheap; skipped if nothing changed.
    pub fn update(&self, status: TrayStatus) {
        {
            let mut s = shared();
            if s.status == status {
                return;
            }
            s.status = status;
        }
        self.post(WM_REFRESH);
    }

    /// New wheel and shortcut options (from the preferences).
    pub fn configure(&self, config: TrayConfig) {
        {
            let mut s = shared();
            if s.config == config {
                return;
            }
            s.config = config;
        }
        self.post(WM_CONFIGURE);
    }

    fn post(&self, msg: u32) {
        // SAFETY: posting to our own window; fails harmlessly if it is gone.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe fn create_window() -> io::Result<HWND> {
    // SAFETY: called on the tray thread; class and window live for the thread's lifetime.
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(io::Error::other)?;
        let class = w!("DetentAgentTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        // A normal, never shown top-level window: message-only windows miss TaskbarCreated
        // and WM_SETTINGCHANGE broadcasts.
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("detent-agent tray"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(io::Error::other)
    }
}

/// The taskbar's own theme (it can differ from the apps' theme). Dark if unknown.
fn light_taskbar() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: valid strings; `value` has `size` bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    r.is_ok() && value == 1
}

/// Builds the icon for the current status, theme and DPI.
fn refresh_icon() {
    let mut s = shared();
    // SAFETY: no preconditions.
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) }.clamp(16, 64) as u32;
    let ico = ico_bytes(s.status.icon, s.light_taskbar);
    let Some((off, len, w)) = pick_image(ico, size) else { return };
    // SAFETY: `off..off + len` is one image of the embedded `.ico` (checked by `pick_image`).
    let icon = unsafe {
        CreateIconFromResourceEx(&ico[off..off + len], true, 0x0003_0000, w as i32, w as i32, LR_DEFAULTCOLOR)
    };
    if let Ok(icon) = icon {
        let old = std::mem::replace(&mut s.hicon, icon.0 as isize);
        if old != 0 {
            // SAFETY: we created `old` and Windows copies icons on NIM_MODIFY; it's unused now.
            unsafe {
                let _ = DestroyIcon(HICON(old as *mut _));
            }
        }
    }
}

fn notify(hwnd: HWND, op: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) {
    let s = shared();
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: HICON(s.hicon as *mut _),
        ..Default::default()
    };
    let tip: Vec<u16> = s.status.tooltip.encode_utf16().take(nid.szTip.len() - 1).collect();
    nid.szTip[..tip.len()].copy_from_slice(&tip);
    drop(s);
    // SAFETY: `nid` is fully initialised and refers to our own window.
    unsafe {
        let _ = Shell_NotifyIconW(op, &nid);
    }
}

fn apply_config(hwnd: HWND, config: TrayConfig) {
    let registered = std::mem::take(&mut shared().registered);
    for id in registered {
        // SAFETY: our own window's hotkey ids.
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
    }
    let mut ok = vec![];
    for (id, key) in [(HOTKEY_LOUDER, config.louder), (HOTKEY_QUIETER, config.quieter)] {
        let Some(k) = key else { continue };
        // SAFETY: registering for our own window; repeats while held are wanted.
        match unsafe { RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(k.modifiers), k.vk) } {
            Ok(()) => ok.push(id),
            Err(e) => tracing::warn!("shortcut not available (taken by another app?): {e}"),
        }
    }
    let mut s = shared();
    s.registered = ok;
    if !config.wheel {
        s.hover = None;
        drop(s);
        raw_input(hwnd, false);
        s = shared();
    }
    s.config = config;
}

fn send(action: TrayAction) {
    let _ = shared().actions.send(action);
}

/// The icon's screen rectangle, if Windows can tell (not while it sits in the overflow).
fn icon_rect(hwnd: HWND) -> Option<RECT> {
    let id = NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    // SAFETY: `id` names our own icon.
    unsafe { Shell_NotifyIconGetRect(&id) }.ok().filter(|r| r.right > r.left)
}

fn raw_input(hwnd: HWND, on: bool) {
    let device = RAWINPUTDEVICE {
        usUsagePage: 0x01, // generic desktop
        usUsage: 0x02,     // mouse
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { hwnd } else { HWND::default() },
    };
    // SAFETY: one valid device description.
    unsafe {
        let _ = RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
    }
}

/// Pointer over the icon: start listening to the wheel.
fn hover_start(hwnd: HWND) {
    let listening = {
        let s = shared();
        !s.config.wheel || s.hover.is_some()
    };
    if listening {
        return;
    }
    if let Some(rect) = icon_rect(hwnd) {
        shared().hover = Some(rect);
        raw_input(hwnd, true);
    }
}

fn on_raw_input(hwnd: HWND, lp: LPARAM) {
    let Some(rect) = shared().hover else { return };
    let mut pt = POINT::default();
    // SAFETY: no preconditions.
    let _ = unsafe { GetCursorPos(&mut pt) };
    if pt.x < rect.left || pt.x >= rect.right || pt.y < rect.top || pt.y >= rect.bottom {
        let mut s = shared();
        s.hover = None;
        s.wheel = WheelInput::default();
        drop(s);
        raw_input(hwnd, false);
        return;
    }
    let mut data = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    // SAFETY: `data` has `size` bytes; the handle comes with this WM_INPUT.
    let n = unsafe {
        GetRawInputData(
            HRAWINPUT(lp.0 as *mut _),
            RID_INPUT,
            Some(&mut data as *mut RAWINPUT as *mut _),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if n == u32::MAX || data.header.dwType != RIM_TYPEMOUSE.0 {
        return;
    }
    // SAFETY: a mouse record (checked above).
    let (flags, delta) = unsafe {
        let b = data.data.mouse.Anonymous.Anonymous;
        (b.usButtonFlags, b.usButtonData as i16)
    };
    let moved = shared().wheel.feed(flags, delta, Instant::now());
    let anchor = Some(ScreenRect { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom });
    match moved {
        Some(WheelMove::Turned(steps)) => send(TrayAction::Wheel { steps, anchor }),
        Some(WheelMove::Pressed) => send(TrayAction::Next { anchor }),
        None => {}
    }
}

unsafe fn menu(hwnd: HWND) {
    let (status_lines, choices, released, has_speakers) = {
        let s = shared();
        (s.status.status_lines.clone(), s.status.choices.clone(), s.status.released, s.status.has_speakers)
    };
    // SAFETY: popup menus owned and destroyed here, shown for our own window.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |m: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
            let t = HSTRING::from(text);
            let _ = AppendMenuW(m, flags, id, PCWSTR(t.as_ptr()));
        };
        if choices.is_empty() {
            for line in &status_lines {
                add(menu, MF_STRING | MF_GRAYED, 0, line);
            }
        } else {
            for (i, c) in choices.iter().enumerate() {
                add(menu, MF_STRING, MENU_PICK + i, &c.line);
            }
            if let Some(i) = choices.iter().position(|c| c.picked) {
                let (first, last) = (MENU_PICK as u32, (MENU_PICK + choices.len() - 1) as u32);
                let _ = CheckMenuRadioItem(menu, first, last, (MENU_PICK + i) as u32, MF_BYCOMMAND.0);
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(menu, MF_STRING, MENU_OPEN, "Open");
        let _ = SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
        let mut sub = None;
        if has_speakers {
            if released {
                add(menu, MF_STRING, MENU_RESUME, "Resume control");
            } else if let Ok(s) = CreatePopupMenu() {
                add(s, MF_STRING, MENU_RELEASE_30M, "30 minutes");
                add(s, MF_STRING, MENU_RELEASE_1H, "1 hour");
                add(s, MF_STRING, MENU_RELEASE_OPEN, "Until I resume");
                add(menu, MF_STRING | MF_POPUP, s.0 as usize, "Release for the Marshall app");
                sub = Some(s);
            }
        }
        add(menu, MF_STRING, MENU_SETTINGS, "Settings");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(menu, MF_STRING, MENU_QUIT, "Quit Detent");
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd); // so the menu closes when clicking elsewhere
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu); // destroys the submenu with it
        let _ = sub;
        match cmd.0 as usize {
            MENU_OPEN => send(TrayAction::Open),
            MENU_RELEASE_30M => send(TrayAction::Release(Some(Duration::from_secs(30 * 60)))),
            MENU_RELEASE_1H => send(TrayAction::Release(Some(Duration::from_secs(60 * 60)))),
            MENU_RELEASE_OPEN => send(TrayAction::Release(None)),
            MENU_RESUME => send(TrayAction::Resume),
            MENU_SETTINGS => send(TrayAction::Settings),
            MENU_QUIT => send(TrayAction::Quit),
            id if (MENU_PICK..MENU_PICK + choices.len()).contains(&id) => {
                send(TrayAction::Pick(choices[id - MENU_PICK].key.clone()));
            }
            _ => {}
        }
    }
}

/// `lp` of WM_SETTINGCHANGE names the changed area; the taskbar theme is "ImmersiveColorSet".
unsafe fn is_color_change(lp: LPARAM) -> bool {
    if lp.0 == 0 {
        return false;
    }
    // SAFETY: for WM_SETTINGCHANGE a non-null lParam is a NUL-terminated string.
    unsafe { PCWSTR(lp.0 as *const u16).to_string() }.is_ok_and(|s| s == "ImmersiveColorSet")
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: called by the system on the tray thread with a valid window.
    unsafe {
        match msg {
            WM_TRAY => {
                match (lp.0 as u32) & 0xffff {
                    WM_LBUTTONUP => send(TrayAction::Open),
                    WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd),
                    WM_MOUSEMOVE => hover_start(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_INPUT => {
                on_raw_input(hwnd, lp);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HOTKEY_LOUDER => send(TrayAction::Shortcut { steps: 1 }),
                    HOTKEY_QUIETER => send(TrayAction::Shortcut { steps: -1 }),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_REFRESH => {
                refresh_icon();
                notify(hwnd, NIM_MODIFY);
                LRESULT(0)
            }
            WM_CONFIGURE => {
                let config = shared().config.clone();
                apply_config(hwnd, config);
                LRESULT(0)
            }
            WM_SETTINGCHANGE if is_color_change(lp) => {
                shared().light_taskbar = light_taskbar();
                refresh_icon();
                notify(hwnd, NIM_MODIFY);
                LRESULT(0)
            }
            WM_DESTROY => {
                notify(hwnd, NIM_DELETE);
                raw_input(hwnd, false);
                PostQuitMessage(0);
                LRESULT(0)
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                // Explorer restarted (or the DPI changed): a fresh icon at the new size.
                refresh_icon();
                notify(hwnd, NIM_ADD);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub use crate::clock::local_time_in;

/// Lets process `pid` (the GUI) bring its window to the front. The shell grants this process
/// that right on a tray click; it is passed on so the panel opens focused.
pub fn allow_foreground(pid: u32) {
    // SAFETY: plain call; failure only means the window may open behind others.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_parse() {
        let k = Hotkey::parse("Ctrl+Alt+Up").unwrap();
        assert_eq!((k.modifiers, k.vk), (MOD_CONTROL.0 | MOD_ALT.0, 0x26));
        assert_eq!(Hotkey::parse("win+shift+f10").unwrap().vk, 0x79);
        assert_eq!(Hotkey::parse("ctrl+k").unwrap().vk, u32::from(b'K'));
        assert!(Hotkey::parse("up").unwrap_err().contains("add ctrl"));
        assert!(Hotkey::parse("ctrl+up+down").is_err());
        assert!(Hotkey::parse("ctrl+banana").is_err());
        assert!(Hotkey::parse("ctrl+f25").is_err());
    }

    #[test]
    fn wheel_turns_and_presses() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut w = WheelInput::default();
        assert_eq!(w.feed(RI_MOUSE_WHEEL, 60, t), None, "half a click");
        assert_eq!(w.feed(RI_MOUSE_WHEEL, 60, t), Some(WheelMove::Turned(1)));
        assert_eq!(w.feed(RI_MOUSE_WHEEL, -240, t), Some(WheelMove::Turned(-2)));
        assert_eq!(w.feed(RI_MOUSE_MIDDLE_UP, 0, t), None, "pressed before it came over the icon");

        // Turns during a press and just after it don't count.
        assert_eq!(w.feed(RI_MOUSE_MIDDLE_DOWN, 0, t), None);
        assert_eq!(w.feed(RI_MOUSE_WHEEL, 120, ms(50)), None);
        assert_eq!(w.feed(RI_MOUSE_MIDDLE_UP, 0, ms(100)), Some(WheelMove::Pressed));
        assert_eq!(w.feed(RI_MOUSE_WHEEL, 120, ms(250)), None);
        assert_eq!(w.feed(RI_MOUSE_WHEEL, 120, ms(300)), Some(WheelMove::Turned(1)));

        // Two quick presses are two presses.
        for at in [310, 330] {
            assert_eq!(w.feed(RI_MOUSE_MIDDLE_DOWN, 0, ms(at)), None);
            assert_eq!(w.feed(RI_MOUSE_MIDDLE_UP, 0, ms(at + 10)), Some(WheelMove::Pressed));
        }
    }

    #[test]
    fn every_design_icon_is_embedded_with_all_sizes() {
        for light in [true, false] {
            let icons = (0..32u8)
                .flat_map(|l| [Icon::Connected(l), Icon::Connecting(l), Icon::Number(l)])
                .chain([Icon::InUse, Icon::NotFound, Icon::Released]);
            for icon in icons {
                let ico = ico_bytes(icon, light);
                for size in [16, 20, 24, 32, 40, 48] {
                    let (_, _, w) = pick_image(ico, size).expect("image");
                    assert_eq!(w, size, "{icon:?} at {size}");
                }
            }
        }
    }

    #[test]
    fn nearest_size_prefers_larger() {
        let ico = ico_bytes(Icon::Released, true);
        assert_eq!(pick_image(ico, 18).unwrap().2, 20);
        assert_eq!(pick_image(ico, 64).unwrap().2, 48);
    }
}
