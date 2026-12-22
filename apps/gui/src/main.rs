//! Detent's GUI: the panel and the readout (design-spec §8, §9), Settings and first-time setup
//! (§10, §11, in `forms.rs`). A client of the agent, which
//! starts it (`--show` on the first tray click) and sends `show_gui` and `wheel` events
//! afterwards. It stays running with its windows hidden and exits when the agent does.
//!
//! Windows are Slint (software renderer, ADR 0012). Slint shows each window once; after that
//! the GUI shows and hides them with Win32 so the readout never takes focus (winit only shows
//! without activating the first time).

#![windows_subsystem = "windows"]

/// The Slint windows and types (generated from `ui/app.slint`).
mod ui {
    #![allow(missing_debug_implementations, clippy::all, clippy::todo)]
    slint::include_modules!();
}
use ui::*;

// Design input, kept exactly as delivered (rustfmt skips it).
#[rustfmt::skip]
#[path = "../../../design/slint/accent.rs"]
mod accent;
mod agent;
mod forms;
mod launch;
mod preview;
mod settings;
mod setup;
mod view;
mod win;

use md_protocol::{
    Command, Event, GuiView, LinkState, Outcome, Preferences, ReasonCode, ScreenRect, SpeakerKey,
    SpeakerSnapshot, VolumeChange,
};
use slint::winit_030::winit::event::{MouseScrollDelta, WindowEvent};
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Model, ModelRc, PhysicalPosition, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use view::Phase;

const PANEL_W: f32 = 360.0;
const PANEL_H: f32 = 448.0;
/// Each other speaker's row (spec §9 "Second speaker").
const ROW_H: f32 = 52.0;
const READOUT_W: f32 = 268.0;
/// The readout hides this long after the last wheel click, or after the speaker answers.
const READOUT_FOR: Duration = Duration::from_secs(2);
/// While connecting it waits for an answer, but not forever.
const READOUT_MAX_WAIT: Duration = Duration::from_secs(10);
/// Panel and readout are slightly see-through (D3 hands-on check): 94 %.
const OPACITY: u8 = 240;
/// A tray click that arrives this soon after the panel lost focus to it closes the panel.
const TOGGLE_GUARD: Duration = Duration::from_millis(400);

struct App {
    pipe: String,
    lane: agent::Lane,
    panel: Panel,
    readout: Readout,
    inputs: Rc<VecModel<InputView>>,
    /// Other speakers' rows in the panel, in `others_keys` order.
    others: Rc<VecModel<OtherView>>,
    others_keys: Vec<SpeakerKey>,
    colors: win::ColorWatch,
    dark: bool,
    contrast: bool,

    settings: Settings,
    settings_inputs: Rc<VecModel<InputFieldView>>,
    settings_tabs: Rc<VecModel<SpeakerTab>>,
    settings_win: forms::Normal,
    set: forms::SettingsLocal,
    setup_window: Setup,
    setup_rows: Rc<VecModel<PairedRow>>,
    setup_win: forms::Normal,
    setup: forms::SetupLocal,
    prefs_lane: agent::Lane,
    /// Preference writes not answered yet; events are skipped meanwhile.
    prefs_in_flight: u32,
    /// The first open waits for the speaker list (no speaker opens setup instead).
    pending_show: Option<GuiView>,
    got_speakers: bool,

    speakers: Vec<SpeakerSnapshot>,
    prefs: Preferences,
    local: view::Local,
    last_pick: Option<u8>,
    refreshing: bool,
    wheel: f32,

    panel_hwnd: Option<isize>,
    panel_started: bool,
    panel_visible: bool,
    panel_hidden_at: Option<Instant>,
    panel_place: Option<win::Placement>,
    tick: Timer,
    settle_timer: Timer,

    readout_hwnd: Option<isize>,
    readout_started: bool,
    readout_visible: bool,
    readout_place: Option<win::Placement>,
    readout_anchor: Option<ScreenRect>,
    readout_wheel_at: Instant,
    readout_until: Instant,
    readout_timer: Timer,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` on the app state. Never call it from inside itself: winit and agent callbacks
/// defer through the event loop first.
fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.borrow_mut().as_mut().map(f))
}

/// Opt-in diagnostics: `DETENT_GUI_LOG=<file>` appends one line per event (no device data).
fn log(msg: impl FnOnce() -> String) {
    use std::io::Write;
    static FILE: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> = std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("DETENT_GUI_LOG")?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(std::sync::Mutex::new)
    });
    if let Some(f) = file
        && let Ok(mut f) = f.lock()
    {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let _ = writeln!(f, "{}.{:03} {}", t.as_secs(), t.subsec_millis(), msg());
    }
}

fn later(f: impl FnOnce(&mut App) + 'static) {
    Timer::single_shot(Duration::ZERO, move || {
        with(f);
    });
}

fn from_thread(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        with(f);
    });
}

#[derive(Debug, Default)]
struct Args {
    pipe: Option<String>,
    show: Option<GuiView>,
    preview: Option<std::path::PathBuf>,
    /// Start the agent if needed (and show `show`, if given), then exit.
    start: bool,
}

fn args() -> Args {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1).peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--pipe" => a.pipe = it.next(),
            "--preview" => a.preview = it.next().map(Into::into),
            "--start" => a.start = true,
            "--show" => {
                a.show = Some(match it.peek().map(String::as_str) {
                    Some("settings") => GuiView::Settings,
                    Some("setup") => GuiView::Setup,
                    _ => GuiView::Panel,
                });
                if matches!(it.peek().map(String::as_str), Some("settings" | "setup" | "panel")) {
                    it.next();
                }
            }
            _ => {}
        }
    }
    a
}

fn main() {
    let args = args();
    if args.start {
        let pipe = args
            .pipe
            .as_deref()
            .map(md_windows::pipe::full_name)
            .or_else(|| md_windows::pipe::default_name().ok());
        if let Some(pipe) = pipe {
            launch::start(&pipe, args.pipe.as_deref(), args.show);
        }
        return;
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        // Both windows: no taskbar button, and the first show doesn't take focus (the panel
        // asks for it itself).
        .with_winit_window_attributes_hook(|a| a.with_skip_taskbar(true).with_active(false))
        .select()
        .expect("Slint backend");

    if let Some(dir) = args.preview {
        preview::run(&dir);
        return;
    }
    let Some(pipe) =
        args.pipe.map(|p| md_windows::pipe::full_name(&p)).or_else(|| md_windows::pipe::default_name().ok())
    else {
        return;
    };

    let panel = Panel::new().expect("panel");
    let readout = Readout::new().expect("readout");
    let inputs = Rc::new(VecModel::default());
    panel.set_inputs(ModelRc::from(inputs.clone()));
    let others = Rc::new(VecModel::default());
    panel.set_others(ModelRc::from(others.clone()));
    let settings = Settings::new().expect("settings");
    let settings_inputs = Rc::new(VecModel::default());
    settings.set_inputs(ModelRc::from(settings_inputs.clone()));
    let settings_tabs = Rc::new(VecModel::default());
    settings.set_tabs(ModelRc::from(settings_tabs.clone()));
    let setup_window = Setup::new().expect("setup");
    let setup_rows = Rc::new(VecModel::default());
    setup_window.set_speakers(ModelRc::from(setup_rows.clone()));
    let colors = win::ColorWatch::start(|| from_thread(|a| a.apply_colors()));
    let now = Instant::now();
    let app = App {
        lane: agent::Lane::start(pipe.clone()),
        prefs_lane: agent::Lane::start(pipe.clone()),
        pipe: pipe.clone(),
        panel,
        readout,
        inputs,
        others,
        others_keys: Vec::new(),
        colors,
        dark: false,
        contrast: false,
        settings,
        settings_inputs,
        settings_tabs,
        settings_win: forms::Normal::default(),
        set: forms::SettingsLocal::default(),
        setup_window,
        setup_rows,
        setup_win: forms::Normal::default(),
        setup: forms::SetupLocal::default(),
        prefs_in_flight: 0,
        pending_show: args.show,
        got_speakers: false,
        speakers: Vec::new(),
        prefs: Preferences::default(),
        local: view::Local::default(),
        last_pick: None,
        refreshing: false,
        wheel: 0.0,
        panel_hwnd: None,
        panel_started: false,
        panel_visible: false,
        panel_hidden_at: None,
        panel_place: None,
        tick: Timer::default(),
        settle_timer: Timer::default(),
        readout_hwnd: None,
        readout_started: false,
        readout_visible: false,
        readout_place: None,
        readout_anchor: None,
        readout_wheel_at: now,
        readout_until: now,
        readout_timer: Timer::default(),
    };
    wire(&app);
    APP.with(|a| *a.borrow_mut() = Some(app));
    with(|a| {
        a.apply_colors();
        a.refresh();
    });

    agent::watch(pipe.clone(), |m| from_thread(move |a| a.on_agent(m)));
    with(|a| a.load_prefs());
    let _ = slint::run_event_loop_until_quit();
}

/// Slint callbacks and winit hooks. Each defers to the event loop before touching the state.
fn wire(app: &App) {
    let p = &app.panel;
    p.on_pick(|step| later(move |a| a.pick(step.clamp(0, 127) as u8)));
    p.on_choose(|i| later(move |a| a.choose(i as usize)));
    p.on_pick_end(|| later(|a| a.pick_end()));
    p.on_keep(|| {
        later(|a| {
            a.local.big_jump = None;
            a.refresh();
        })
    });
    p.on_nudge(|d| later(move |a| a.change_by(d)));
    p.on_home(|| later(|a| a.home()));
    p.on_action(|| later(|a| a.action()));
    p.on_input(|i| later(move |a| a.switch_input(i as usize)));
    p.on_release_choose(|| {
        later(|a| {
            a.local.choosing_release = true;
            a.refresh();
        })
    });
    p.on_keep_control(|| {
        later(|a| {
            a.local.choosing_release = false;
            a.refresh();
        })
    });
    p.on_release(|secs| later(move |a| a.release(secs)));
    p.on_settings(|| later(|a| a.open_settings()));
    p.on_escape(|| later(|a| a.hide_panel()));

    p.window().on_winit_window_event(|_, ev| {
        match ev {
            WindowEvent::Focused(f) if !*f => later(|a| {
                log(|| format!("panel lost focus (visible: {})", a.panel_visible));
                if a.panel_visible {
                    a.hide_panel();
                }
            }),
            WindowEvent::Focused(_) => log(|| "panel focused".into()),
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match *delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                later(move |a| a.panel_wheel(lines));
            }
            _ => {}
        }
        post_show_soon();
        EventResult::Propagate
    });
    app.readout.window().on_winit_window_event(|_, _| {
        post_show_soon();
        EventResult::Propagate
    });
    forms::wire_settings(&app.settings);
    forms::wire_setup(&app.setup_window);
}

/// A first show waits for its winit window (set when Slint shows a window the first time).
static FIRST_SHOW: AtomicBool = AtomicBool::new(false);

fn post_show_soon() {
    if FIRST_SHOW.swap(false, Ordering::Relaxed) {
        later(|a| a.post_show());
    }
}

impl App {
    // -----------------------------------------------------------------------------------------
    // Agent

    fn on_agent(&mut self, m: agent::FromAgent) {
        match m {
            agent::FromAgent::Speakers(v) => {
                self.speakers = v;
                for s in self.speakers.clone() {
                    self.setup_snapshot(&s);
                }
                self.snapshot_changed();
                if !self.got_speakers {
                    self.got_speakers = true;
                    if let Some(v) = self.pending_show.take() {
                        self.show_gui(v);
                    }
                }
            }
            agent::FromAgent::Event(e) => match *e {
                Event::Speaker { speaker } => self.update_speaker(speaker),
                Event::SpeakerRemoved { speaker } => {
                    self.speakers.retain(|s| s.key != speaker);
                    self.snapshot_changed();
                }
                // Our own writes answer with the stored result.
                Event::Preferences { preferences } if self.prefs_in_flight == 0 => {
                    self.set_prefs(preferences);
                    self.settings_prefs_arrived();
                }
                Event::ShowGui { view } => self.show_gui(view),
                Event::Wheel { speaker, steps, anchor } => self.tray_wheel(speaker, steps, anchor),
                _ => {}
            },
            // The agent quit (or isn't there): so does the GUI.
            agent::FromAgent::Closed => {
                log(|| "agent connection closed; exiting".into());
                let _ = slint::quit_event_loop();
            }
        }
    }

    fn update_speaker(&mut self, s: SpeakerSnapshot) {
        self.setup_snapshot(&s);
        match self.speakers.iter_mut().find(|x| x.key == s.key) {
            Some(x) => *x = s,
            None => self.speakers.push(s),
        }
        self.snapshot_changed();
    }

    fn load_prefs(&mut self) {
        agent::request(
            &self.pipe,
            Command::Preferences,
            Box::new(|r| {
                if let Ok(Outcome::Ok(d)) = r
                    && let Some(p) = d.preferences
                {
                    from_thread(move |a| {
                        a.set_prefs(p);
                        a.settings_prefs_arrived();
                    });
                }
            }),
        );
    }

    fn set_prefs(&mut self, p: Preferences) {
        // Another speaker was picked (tray menu, another client): the panel's own state
        // belonged to the old one.
        if p.default_speaker != self.prefs.default_speaker {
            self.forget_local();
        }
        self.prefs = p;
        self.apply_colors();
        self.snapshot_changed();
    }

    /// The speaker the panel and readout show: the picked one.
    fn shown(&self) -> Option<&SpeakerSnapshot> {
        self.default_speaker()
    }

    /// The picked speaker (stored as `default_speaker`; the panel, the tray wheel, shortcuts and
    /// the CLI follow it), else the first.
    fn default_speaker(&self) -> Option<&SpeakerSnapshot> {
        let default = self.prefs.default_speaker.as_ref();
        default.and_then(|k| self.speakers.iter().find(|s| &s.key == k)).or_else(|| self.speakers.first())
    }

    /// A row in the panel: picks that speaker. It takes the main position and stays picked
    /// (the tray wheel, shortcuts and CLI follow) until another one is picked.
    fn choose(&mut self, i: usize) {
        let Some(key) = self.others_keys.get(i).cloned() else { return };
        self.forget_local();
        self.change_prefs(|p| p.default_speaker = Some(key));
        self.read_now(true);
        self.panel.invoke_focus_start();
    }

    /// The GUI's own state (pending, big jump, drag) belongs to the speaker shown; another one
    /// starts over.
    fn forget_local(&mut self) {
        self.local = view::Local::default();
        self.last_pick = None;
    }

    fn opacity(&self) -> u8 {
        if self.contrast { 255 } else { OPACITY }
    }

    fn shown_key(&self) -> Option<SpeakerKey> {
        self.shown().map(|s| s.key.clone())
    }

    fn snapshot_changed(&mut self) {
        let now = Instant::now();
        if let Some(s) = self.shown().cloned() {
            let before = self.local.confirmed;
            let was_pending = self.local.pending_since.is_some();
            self.local.on_snapshot(&s, now);
            if !was_pending && self.local.pending_since.is_some() {
                // Show "asked for" if the speaker hasn't confirmed by then.
                Timer::single_shot(view::PENDING_GRACE, || {
                    with(|a| a.refresh());
                });
            }
            if before != self.local.confirmed {
                self.last_pick = None;
            }
            if self.readout_visible && !matches!(view::phase(&s), Phase::Connecting | Phase::Retrying) {
                self.readout_until = self.readout_until.max(now + READOUT_FOR);
            }
        }
        self.refresh();
    }

    // -----------------------------------------------------------------------------------------
    // Drawing

    fn refresh(&mut self) {
        let now = Instant::now();
        self.local.expire(now);
        let shown = self.shown().cloned();
        let t = view::panel(shown.as_ref(), &self.prefs, &self.local, now, &md_windows::clock::local_time_in);
        self.panel.set_view(panel_view(&t));
        let inputs = input_views(&t);
        // Update in place: replacing the model would drop keyboard focus.
        if self.inputs.row_count() == inputs.len() {
            for (i, v) in inputs.into_iter().enumerate() {
                if self.inputs.row_data(i).as_ref() != Some(&v) {
                    self.inputs.set_row_data(i, v);
                }
            }
        } else {
            self.inputs.set_vec(inputs);
        }
        if let Some(s) = &shown {
            self.readout.set_view(readout_view(view::readout(s, &self.prefs, &self.local, now)));
        }
        self.refresh_others(shown.as_ref(), now);
        self.settings_refresh();
        self.setup_refresh();
    }

    /// The other speakers' rows: mark, name, level (spec §9 "Second speaker").
    fn refresh_others(&mut self, shown: Option<&SpeakerSnapshot>, now: Instant) {
        let others: Vec<&SpeakerSnapshot> =
            self.speakers.iter().filter(|s| Some(&s.key) != shown.map(|m| &m.key)).collect();
        let rows = other_views(&others, &self.prefs, now);
        let keys: Vec<SpeakerKey> = others.iter().map(|s| s.key.clone()).collect();
        let resize = rows.len() != self.others.row_count();
        if self.others.row_count() == rows.len() {
            for (i, v) in rows.into_iter().enumerate() {
                if self.others.row_data(i).as_ref() != Some(&v) {
                    self.others.set_row_data(i, v);
                }
            }
        } else {
            self.others.set_vec(rows);
        }
        self.others_keys = keys;
        if resize && self.panel_visible {
            self.place_panel();
        }
    }

    fn panel_height(&self) -> f32 {
        PANEL_H + ROW_H * self.others.row_count() as f32
    }

    /// Keeps the open panel above the taskbar when its height changes.
    fn place_panel(&mut self) {
        let p = win::panel_placement(PANEL_W, self.panel_height());
        match self.panel_hwnd {
            Some(h) => win::place(h, p, false),
            None => self.panel_place = Some(p),
        }
    }

    fn apply_colors(&mut self) {
        use md_protocol::Theme as Choice;
        let sys = self.colors.read();
        let dark = match self.prefs.theme {
            Choice::Light => false,
            Choice::Dark => true,
            _ => sys.apps_dark,
        };
        let windows_accent = if dark { sys.accent_for_dark } else { sys.accent_for_light };
        let mut t = accent::accent_tokens(windows_accent, dark);
        // A contrast theme's system colors win over the theme choice and the tokens (spec §4).
        let dark = match sys.contrast {
            Some(c) => {
                t.accent = c.highlight;
                t.on_accent = c.highlight_text;
                t.accent_text = c.link;
                c.window.iter().map(|&v| u32::from(v)).sum::<u32>() < 3 * 128
            }
            None => dark,
        };
        for g in [
            self.panel.global::<Theme>(),
            self.readout.global::<Theme>(),
            self.settings.global::<Theme>(),
            self.setup_window.global::<Theme>(),
        ] {
            set_contrast(&g, sys.contrast);
            set_theme(g, dark, t);
        }
        self.dark = dark;
        let windows = [self.panel_hwnd, self.readout_hwnd, self.settings_win.hwnd, self.setup_win.hwnd];
        for h in windows.into_iter().flatten() {
            win::frame(h, dark);
        }
        // See-through text is harder to read; a contrast theme gets solid windows.
        let alpha = if sys.contrast.is_some() { 255 } else { OPACITY };
        for h in [self.panel_hwnd, self.readout_hwnd].into_iter().flatten() {
            win::opacity(h, alpha);
        }
        self.contrast = sys.contrast.is_some();
    }

    // -----------------------------------------------------------------------------------------
    // Windows

    fn show_gui(&mut self, v: GuiView) {
        log(|| format!("show_gui {v:?} (visible: {})", self.panel_visible));
        if !self.got_speakers {
            self.pending_show = Some(v);
            return;
        }
        match v {
            GuiView::Settings => return self.open_settings(),
            GuiView::Setup => return self.open_setup(),
            // Nothing to control yet: set one up.
            _ if self.speakers.is_empty() && !self.panel_visible => return self.open_setup(),
            _ => {}
        }
        if self.panel_visible {
            self.hide_panel();
        } else if self.panel_hidden_at.is_some_and(|t| t.elapsed() < TOGGLE_GUARD) {
            // This tray click took the focus away and closed the panel already.
        } else {
            self.show_panel();
        }
    }

    fn show_panel(&mut self) {
        log(|| format!("show panel (started: {}, hwnd: {})", self.panel_started, self.panel_hwnd.is_some()));
        self.hide_readout();
        self.local.choosing_release = false;
        self.refresh();
        let p = win::panel_placement(PANEL_W, self.panel_height());
        self.panel_visible = true;
        match (self.panel_started, self.panel_hwnd) {
            (false, _) => {
                self.panel_started = true;
                self.panel.window().set_position(PhysicalPosition::new(p.x, p.y));
                self.panel_place = Some(p);
                FIRST_SHOW.store(true, Ordering::Relaxed);
                let _ = self.panel.show();
            }
            (true, Some(h)) => {
                win::place(h, p, true);
                win::foreground(h);
                self.panel.invoke_focus_start();
            }
            (true, None) => {
                self.panel_place = Some(p);
                FIRST_SHOW.store(true, Ordering::Relaxed);
            }
        }
        // Read on open, then about once a second (knob turns show up).
        self.read_now(true);
        self.tick.start(TimerMode::Repeated, Duration::from_secs(1), || {
            with(|a| a.panel_tick());
        });
    }

    fn hide_panel(&mut self) {
        log(|| "hide panel".into());
        if let Some(h) = self.panel_hwnd {
            win::hide(h);
        }
        self.panel_visible = false;
        self.panel_hidden_at = Some(Instant::now());
        self.tick.stop();
        self.local.big_jump = None;
        self.local.choosing_release = false;
        self.local.drag_start = None;
        self.local.drag_to = None;
        self.settle_soon();
        self.wheel = 0.0;
    }

    fn panel_tick(&mut self) {
        if self.panel_hwnd.is_some_and(|h| !win::is_visible(h)) {
            self.panel_visible = false;
            self.tick.stop();
            return;
        }
        let held = self.shown().is_some_and(|s| s.link.state == LinkState::Held);
        self.read_now(held);
        if self.local.expire(Instant::now()) {
            self.refresh();
        }
    }

    /// Finishes a first show once winit created the window: styles, corners, exact place.
    fn post_show(&mut self) {
        if self.panel_hwnd.is_none() && self.panel_started {
            self.panel_hwnd = win::hwnd_of(self.panel.window());
            if let Some(h) = self.panel_hwnd {
                log(|| format!("panel window ready (visible: {})", self.panel_visible));
                win::tool_window(h, false);
                win::opacity(h, self.opacity());
                win::frame(h, self.dark);
                if let Some(p) = self.panel_place.take() {
                    win::place(h, p, self.panel_visible);
                }
                if self.panel_visible {
                    win::foreground(h);
                    self.panel.invoke_focus_start();
                } else {
                    win::hide(h);
                }
            }
        }
        if self.readout_hwnd.is_none() && self.readout_started {
            self.readout_hwnd = win::hwnd_of(self.readout.window());
            if let Some(h) = self.readout_hwnd {
                win::tool_window(h, true);
                win::opacity(h, self.opacity());
                win::frame(h, self.dark);
                match self.readout_place.take() {
                    Some(p) if self.readout_visible => win::place(h, p, true),
                    _ => win::hide(h),
                }
            }
        }
        self.finish_normal();
        let unfinished = |started: bool, hwnd: Option<isize>| started && hwnd.is_none();
        if unfinished(self.panel_started, self.panel_hwnd)
            || unfinished(self.readout_started, self.readout_hwnd)
            || self.settings_win.unfinished()
            || self.setup_win.unfinished()
        {
            FIRST_SHOW.store(true, Ordering::Relaxed);
        }
    }

    fn tray_wheel(&mut self, key: SpeakerKey, steps: i32, anchor: Option<ScreenRect>) {
        log(|| format!("tray wheel {steps} (panel visible: {})", self.panel_visible));
        // The wheel was pressed: `key` is the picked speaker now. The preferences that say so
        // come on another channel, maybe later.
        if steps == 0 && self.prefs.default_speaker.as_ref() != Some(&key) {
            self.set_prefs(Preferences { default_speaker: Some(key.clone()), ..self.prefs.clone() });
        }
        if self.panel_visible || self.shown_key().as_ref() != Some(&key) {
            return; // the open panel shows the change itself
        }
        let Some(s) = self.shown().cloned() else { return };
        match view::phase(&s) {
            _ if steps == 0 => {}
            // The agent sends it; show where it's going at once.
            Phase::Held => {
                self.local.nudge_to(&s, steps, Instant::now());
                self.settle_soon();
            }
            // It waits for the speaker (and starts an attempt).
            Phase::Connecting | Phase::Retrying | Phase::InUse | Phase::NotSeen => {
                self.local.tray_waiting += steps
            }
            Phase::Released => {}
        }
        self.readout_anchor = anchor.or(self.readout_anchor);
        let now = Instant::now();
        self.readout_wheel_at = now;
        self.readout_until = now + READOUT_FOR;
        self.refresh();
        self.show_readout();
    }

    fn show_readout(&mut self) {
        let h = if self.readout.get_view().message.is_empty() { 66.0 } else { 92.0 };
        let p = win::readout_placement(self.readout_anchor, READOUT_W, h);
        self.readout_visible = true;
        match (self.readout_started, self.readout_hwnd) {
            (false, _) => {
                self.readout_started = true;
                self.readout.window().set_position(PhysicalPosition::new(p.x, p.y));
                self.readout_place = Some(p);
                FIRST_SHOW.store(true, Ordering::Relaxed);
                let _ = self.readout.show();
            }
            (true, Some(hw)) => win::place(hw, p, true),
            (true, None) => {
                self.readout_place = Some(p);
                FIRST_SHOW.store(true, Ordering::Relaxed);
            }
        }
        self.readout_timer.start(TimerMode::Repeated, Duration::from_millis(250), || {
            with(|a| a.readout_tick());
        });
    }

    fn readout_tick(&mut self) {
        let now = Instant::now();
        let waiting =
            self.shown().is_some_and(|s| matches!(view::phase(s), Phase::Connecting | Phase::Retrying))
                && self.local.tray_waiting != 0;
        if waiting && now.duration_since(self.readout_wheel_at) < READOUT_MAX_WAIT {
            return;
        }
        if now >= self.readout_until {
            self.hide_readout();
        } else if let Some(h) = self.readout_hwnd {
            // The message may have come or gone: keep the height right.
            let hgt = if self.readout.get_view().message.is_empty() { 66.0 } else { 92.0 };
            win::place(h, win::readout_placement(self.readout_anchor, READOUT_W, hgt), true);
        }
    }

    fn hide_readout(&mut self) {
        if let Some(h) = self.readout_hwnd {
            win::hide(h);
        }
        self.readout_visible = false;
        self.readout_timer.stop();
        self.local.tray_waiting = 0;
    }

    // -----------------------------------------------------------------------------------------
    // Commands

    fn read_now(&mut self, refresh: bool) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let cmd = Command::Status { speaker: self.shown_key(), refresh };
        agent::request(
            &self.pipe,
            cmd,
            Box::new(|r| {
                from_thread(move |a| {
                    // Only the ordered event stream updates the state: a reply can arrive
                    // after a newer event and would show an older value.
                    let _ = r;
                    a.refreshing = false;
                })
            }),
        );
    }

    fn phase(&self) -> Option<Phase> {
        self.shown().map(view::phase)
    }

    /// The level control was pressed or dragged.
    fn pick(&mut self, step: u8) {
        let Some(s) = self.shown().cloned() else { return };
        let limit = s.volume_limit.unwrap_or(31).min(s.volume_max.unwrap_or(31));
        let send = self.local.drag(&s, step.min(limit), Instant::now());
        self.refresh();
        if let Some(v) = send
            && self.last_pick != Some(v)
        {
            self.last_pick = Some(v);
            self.set_volume(v, false);
        }
    }

    /// The level control was let go.
    fn pick_end(&mut self) {
        self.last_pick = None;
        self.local.drag_end(Instant::now());
        self.settle_soon();
        self.refresh();
    }

    fn home(&mut self) {
        if self.phase().is_some_and(|p| matches!(p, Phase::Held | Phase::Connecting | Phase::Retrying)) {
            self.local.nudge();
            self.local.active = Some(0);
            self.local.touch(Instant::now());
            self.set_volume(0, false);
        }
    }

    /// An absolute change through the ordered lane (latest wins).
    fn set_volume(&mut self, v: u8, force: bool) {
        let held = self.phase() == Some(Phase::Held);
        if held {
            self.local.active = Some(v);
            self.local.touch(Instant::now());
        } else {
            self.local.asked = Some(v);
        }
        self.local.in_flight += 1;
        self.refresh();
        let change = VolumeChange::Set(v);
        let cmd = Command::Volume { speaker: self.shown_key(), change, force, clamp: false };
        self.lane.send(
            cmd,
            Box::new(move |r| {
                from_thread(move |a| {
                    a.local.asked = None;
                    a.volume_done(change, force, r);
                })
            }),
        );
    }

    /// Minus, plus, arrow keys and the wheel on the panel.
    fn change_by(&mut self, d: i32) {
        let Some(s) = self.shown().cloned() else { return };
        match view::phase(&s) {
            Phase::Released => return,
            Phase::Held => {
                self.local.nudge_to(&s, d, Instant::now());
            }
            _ => {
                self.local.nudge();
                self.local.waiting += d;
            }
        }
        self.last_pick = None;
        self.local.in_flight += 1;
        self.refresh();
        let counted = if view::phase(&s) == Phase::Held { 0 } else { d };
        let change = VolumeChange::By(d.clamp(-31, 31) as i16);
        let cmd = Command::Volume { speaker: Some(s.key), change, force: false, clamp: true };
        agent::request(
            &self.pipe,
            cmd,
            Box::new(move |r| {
                from_thread(move |a| {
                    a.local.waiting -= counted;
                    a.volume_done(change, false, r);
                })
            }),
        );
    }

    fn panel_wheel(&mut self, lines: f32) {
        if !self.panel_visible {
            return;
        }
        self.wheel += lines;
        let steps = self.wheel.trunc();
        self.wheel -= steps;
        if steps != 0.0 {
            self.change_by(steps as i32);
        }
    }

    /// Re-checks once things have been quiet for [`view::SETTLE_AFTER`].
    fn settle_soon(&mut self) {
        self.settle_timer.start(
            TimerMode::SingleShot,
            view::SETTLE_AFTER + Duration::from_millis(20),
            || {
                with(|a| {
                    if let Some(s) = a.shown().cloned()
                        && a.local.settle(&s, Instant::now())
                    {
                        a.refresh();
                    }
                });
            },
        );
    }

    fn volume_done(&mut self, change: VolumeChange, force: bool, r: Result<Outcome, String>) {
        self.local.in_flight = self.local.in_flight.saturating_sub(1);
        self.local.touch(Instant::now());
        if let Some(s) = self.shown().cloned() {
            self.local.settle(&s, Instant::now());
        }
        self.settle_soon();
        match r {
            Ok(Outcome::Ok(_)) => {
                self.local.refused = None;
                self.refresh();
            }
            Ok(Outcome::Error(e)) => {
                let held = self.phase() == Some(Phase::Held);
                match (e.code, change) {
                    // The knob moved down since the last read: ask, like a big jump.
                    (ReasonCode::Capped, VolumeChange::Set(v)) if self.local.drag_start.is_none() => {
                        self.local.active = None;
                        self.local.big_jump = Some((v, Instant::now()));
                    }
                    (ReasonCode::Timeout | ReasonCode::Protocol | ReasonCode::Internal, _) if held => {
                        self.local.refused = Some(view::Retry { change, force });
                    }
                    // A late change is dropped, never saved (spec §7).
                    _ => {}
                }
                self.refresh();
            }
            Err(_) => self.refresh(),
        }
    }

    fn action(&mut self) {
        let Some(t) = self.shown().cloned() else { return };
        let text = view::panel(Some(&t), &self.prefs, &self.local, Instant::now(), &|_| None);
        let key = Some(t.key.clone());
        match text.action {
            view::Action::Steps => {}
            view::Action::GoTo(v) => {
                self.local.big_jump = None;
                self.set_volume(v, true);
            }
            view::Action::TryAgain => match self.local.refused.take() {
                Some(view::Retry { change: VolumeChange::Set(v), force }) => self.set_volume(v, force),
                Some(view::Retry { change: VolumeChange::By(d), .. }) => self.change_by(i32::from(d)),
                None => {}
            },
            view::Action::TryNow => self.simple(Command::Status { speaker: key, refresh: true }),
            view::Action::Resume => self.simple(Command::Resume { speaker: key }),
        }
    }

    fn release(&mut self, secs: i32) {
        self.local.choosing_release = false;
        let for_secs = (secs > 0).then_some(secs as u64);
        self.simple(Command::Release { speaker: self.shown_key(), for_secs });
        self.refresh();
    }

    fn switch_input(&mut self, i: usize) {
        let Some(s) = self.shown().cloned() else { return };
        let text = view::panel(Some(&s), &self.prefs, &self.local, Instant::now(), &|_| None);
        let Some(to) = text.inputs.get(i).map(|x| x.source) else { return };
        let from = s.source.as_ref().map(|v| v.value);
        if from == Some(to) && self.local.switching.is_none() {
            return;
        }
        self.local.switching = Some((to, from));
        self.local.switch_seen = false;
        self.local.switch_failed = None;
        self.local.bluetooth_hint_until = None;
        self.refresh();
        agent::request(
            &self.pipe,
            Command::Source { speaker: Some(s.key), source: to },
            Box::new(|r| {
                from_thread(move |a| match r {
                    Ok(Outcome::Ok(_)) => {}
                    _ => {
                        a.local.switching = None;
                        a.refresh();
                    }
                })
            }),
        );
    }

    /// A command whose effect shows through events.
    fn simple(&mut self, cmd: Command) {
        agent::request(
            &self.pipe,
            cmd,
            Box::new(|r| {
                // State arrives as events; the reply only matters for errors (none shown yet).
                let _ = r;
                from_thread(|a| a.refresh())
            }),
        );
    }
}

// ---------------------------------------------------------------------------------------------
// View model to Slint

fn panel_view(t: &view::PanelText) -> PanelView {
    PanelView {
        has_speaker: t.has_speaker,
        name: t.name.as_str().into(),
        state_word: t.state_word.as_str().into(),
        steps: i32::from(t.max),
        mark_kind: mark_kind(t.mark),
        mark_notch: view::notch(t.mark_level, t.max).into(),
        mark_live: t.mark_live,
        level: t.level,
        target: t.target,
        limit: t.limit,
        confirmed: t.confirmed,
        number: t.number,
        number_sure: t.number_sure,
        message: t.message.as_str().into(),
        action: match t.action {
            view::Action::Steps => Action::Steps,
            view::Action::TryNow => Action::TryNow,
            view::Action::Resume => Action::Resume,
            view::Action::GoTo(_) => Action::GoTo,
            view::Action::TryAgain => Action::TryAgain,
        },
        action_label: t.action_label().into(),
        keep_label: t.keep_label().into(),
        enabled: t.enabled,
        footer: match t.footer {
            view::Footer::Link => Footer::Link,
            view::Footer::Choosing => Footer::Choosing,
            view::Footer::Released => Footer::Released,
            view::Footer::None => Footer::None,
        },
        a11y_value: t.a11y_value().into(),
    }
}

fn input_views(t: &view::PanelText) -> Vec<InputView> {
    t.inputs
        .iter()
        .map(|i| InputView {
            label: i.label.as_str().into(),
            name: i.name.as_str().into(),
            selected: i.selected,
            live: i.live,
            outline: i.outline,
        })
        .collect()
}

/// Rows for the panel's other speakers: mark, name, level (spec §9 "Second speaker").
fn other_views(others: &[&SpeakerSnapshot], prefs: &Preferences, now: Instant) -> Vec<OtherView> {
    let none = view::Local::default();
    others
        .iter()
        .map(|s| {
            let t = view::panel(Some(s), prefs, &none, now, &md_windows::clock::local_time_in);
            let state = if t.state_word.is_empty() { String::new() } else { format!(", {}", t.state_word) };
            OtherView {
                name: t.name.as_str().into(),
                number: if s.volume.is_some() { t.number.to_string().into() } else { "".into() },
                number_sure: t.number_sure,
                mark_kind: mark_kind(t.mark),
                mark_notch: view::notch(t.mark_level, t.max).into(),
                mark_live: t.mark_live,
                a11y: format!("{}, volume {} of {}{state}", t.name, t.number, t.max).into(),
            }
        })
        .collect()
}

fn mark_kind(m: view::MarkKind) -> MarkKind {
    match m {
        view::MarkKind::Knob => MarkKind::Knob,
        view::MarkKind::Ring => MarkKind::Ring,
        view::MarkKind::RingDot => MarkKind::RingDot,
        view::MarkKind::Broken => MarkKind::Broken,
        view::MarkKind::Empty => MarkKind::Empty,
    }
}

fn readout_view(r: view::ReadoutText) -> ReadoutView {
    ReadoutView {
        steps: i32::from(r.max),
        name: r.name.into(),
        number: r.number,
        number_sure: r.number_sure,
        level: r.level,
        target: r.target,
        confirmed: r.confirmed,
        message: r.message.into(),
    }
}

/// A contrast theme's system colors, or back to the tokens.
fn set_contrast(g: &Theme<'_>, c: Option<win::Contrast>) {
    let rgb = |v: [u8; 3]| slint::Color::from_rgb_u8(v[0], v[1], v[2]);
    g.set_contrast(c.is_some());
    if let Some(c) = c {
        g.set_sys_window(rgb(c.window));
        g.set_sys_window_text(rgb(c.window_text));
        g.set_sys_button(rgb(c.button));
        g.set_sys_gray_text(rgb(c.gray_text));
    }
}

/// Sets the theme tokens on a window's `Theme` global (each window has its own).
fn set_theme(g: Theme<'_>, dark: bool, t: accent::AccentTokens) {
    let c = |v: accent::Rgb| slint::Color::from_rgb_u8(v[0], v[1], v[2]);
    g.set_dark(dark);
    g.set_accent(c(t.accent));
    g.set_on_accent(c(t.on_accent));
    g.set_accent_text(c(t.accent_text));
}
