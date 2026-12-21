//! The Settings and first-time setup windows (spec §10, §11): opening them as normal windows,
//! and turning their callbacks into preference changes and setup steps. What they show and
//! mean is decided in `settings.rs` and `setup.rs`.

use crate::settings::{self, Recorded};
use crate::setup::{self, Step};
use crate::ui::{
    InputFieldView, PairedRow, Settings, SettingsView, Setup as SetupWindow, SetupStep, SetupView, SpeakerTab,
};
use crate::{App, FIRST_SHOW, agent, from_thread, later, log, view, win};
use md_protocol::{
    Command, LinkState, Outcome, Preferences, Source, SpeakerKey, SpeakerSnapshot, Theme, VolumeChange,
};
use slint::winit_030::winit::event::{MouseScrollDelta, WindowEvent};
use slint::winit_030::winit::platform::windows::WindowExtWindows;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{CloseRequestResponse, ComponentHandle, Model, PhysicalPosition, Timer, TimerMode};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The Settings window's size (fixed, as in `settings.slint`).
pub const SETTINGS_W: f32 = 540.0;
pub const SETTINGS_H: f32 = 680.0;
pub const SETUP_W: f32 = 382.0;
pub const SETUP_H: f32 = 530.0;
/// Typing applies once it pauses this long (or at once on Enter or leaving the field).
const EDIT_AFTER: Duration = Duration::from_millis(600);

/// A normal window: title bar, taskbar button, focus like any app window.
#[derive(Debug, Default)]
pub struct Normal {
    pub hwnd: Option<isize>,
    pub started: bool,
    place: Option<win::Placement>,
}

impl Normal {
    pub fn showing(&self) -> bool {
        self.hwnd.map(win::is_visible).unwrap_or(self.started)
    }

    fn open<C: ComponentHandle>(&mut self, c: &C, w: f32, h: f32) {
        if self.started {
            let _ = c.show();
            if let Some(h) = self.hwnd {
                win::bring_up(h);
            }
            return;
        }
        self.started = true;
        let p = win::center_placement(w, h);
        // Roughly right for the frame; `finish` puts the client area exactly.
        c.window().set_position(PhysicalPosition::new(p.x - 8, p.y - 31));
        self.place = Some(p);
        FIRST_SHOW.store(true, Ordering::Relaxed);
        let _ = c.show();
    }

    /// Once winit made the window: taskbar button, frame, place, front. True when it just did.
    fn finish<C: ComponentHandle>(&mut self, c: &C, dark: bool) -> bool {
        if self.hwnd.is_some() || !self.started {
            return false;
        }
        self.hwnd = win::hwnd_of(c.window());
        let Some(h) = self.hwnd else { return false };
        c.window().with_winit_window(|w| w.set_skip_taskbar(false));
        win::frame(h, dark);
        if let Some(p) = self.place.take() {
            win::move_normal(h, p);
        }
        win::bring_up(h);
        true
    }

    pub fn unfinished(&self) -> bool {
        self.started && self.hwnd.is_none()
    }
}

/// Settings window state next to the preferences.
#[derive(Default)]
pub struct SettingsLocal {
    /// What the fields were loaded from.
    pub fields: settings::Fields,
    /// 0 none, 1 louder, 2 quieter.
    pub recording: i32,
    pub hint: &'static str,
    pub confirm_forget: bool,
    /// The tab shown was clicked, not just the picked speaker's.
    picked: bool,
    edit: Option<Edit>,
    edit_timer: Timer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Edit {
    Name(String),
    Limit(String),
    Input(Source, String),
}

impl Edit {
    fn same_field(&self, other: &Edit) -> bool {
        match (self, other) {
            (Edit::Name(_), Edit::Name(_)) | (Edit::Limit(_), Edit::Limit(_)) => true,
            (Edit::Input(a, _), Edit::Input(b, _)) => a == b,
            _ => false,
        }
    }
}

/// Setup window state.
#[derive(Default)]
pub struct SetupLocal {
    pub state: setup::Setup,
    paired_out: bool,
    wheel: f32,
    timer: Timer,
    last_step: Step,
}

pub fn wire_settings(w: &Settings) {
    w.on_add_speaker(|| later(|a| a.open_setup()));
    w.on_pick_speaker(|i| later(move |a| a.settings_pick(i.max(0) as usize)));
    w.on_forget_ask(|| {
        later(|a| {
            a.set.confirm_forget = true;
            a.settings_refresh();
            a.settings.invoke_focus_keep();
        })
    });
    w.on_forget(|yes| later(move |a| a.forget_answer(yes)));
    w.on_name_edited(|t, done| later(move |a| a.settings_edit(Edit::Name(t.into()), done)));
    w.on_limit_edited(|t, done| later(move |a| a.settings_edit(Edit::Limit(t.into()), done)));
    w.on_input_edited(|i, t, done| {
        later(move |a| {
            let Some(src) = a.set.fields.inputs.get(i as usize).map(|f| f.source) else { return };
            a.settings_edit(Edit::Input(src, t.into()), done);
        })
    });
    w.on_toggle_wheel(|| later(|a| a.change_prefs(|p| p.wheel = !p.wheel)));
    w.on_toggle_autostart(|| later(|a| a.change_prefs(|p| p.autostart = !p.autostart)));
    w.on_theme(|i| {
        later(move |a| {
            let t = match i {
                1 => Theme::Light,
                2 => Theme::Dark,
                _ => Theme::System,
            };
            a.change_prefs(|p| p.theme = t);
        })
    });
    w.on_record(|which| {
        later(move |a| {
            a.set.recording = if a.set.recording == which { 0 } else { which };
            a.set.hint = settings::RECORD_HINT;
            a.settings_refresh();
        })
    });
    w.on_key(|which, text, ctrl, alt, shift, win| {
        later(move |a| a.shortcut_key(which, settings::record(&text, ctrl, alt, shift, win)))
    });
    w.on_record_lost(|which| {
        later(move |a| {
            if a.set.recording == which {
                a.set.recording = 0;
                a.settings_refresh();
            }
        })
    });
    w.on_quit(|| later(|a| a.simple(Command::Quit)));
    w.window().on_close_requested(|| {
        later(|a| {
            a.apply_edit();
            a.set.recording = 0;
            a.set.confirm_forget = false;
            a.settings_refresh();
        });
        CloseRequestResponse::HideWindow
    });
    w.window().on_winit_window_event(|_, _| {
        crate::post_show_soon();
        EventResult::Propagate
    });
}

pub fn wire_setup(w: &SetupWindow) {
    w.on_select(|i| {
        later(move |a| {
            a.setup.state.select(i.max(0) as usize);
            a.setup_refresh();
        })
    });
    w.on_look_again(|| {
        later(|a| {
            a.setup.state.looking = true;
            a.setup_after(setup::Send::Nothing);
        })
    });
    w.on_connect(|| {
        later(|a| {
            let out = a.setup.state.connect(Instant::now());
            a.setup_after(out);
        })
    });
    w.on_pair(|| {
        later(|a| {
            let out = a.setup.state.start_pair();
            a.setup_after(out);
        })
    });
    w.on_cancel(|| {
        later(|a| {
            let out = a.setup.state.cancel();
            a.setup_after(out);
        })
    });
    w.on_nudge(|d| later(move |a| a.setup_nudge(d)));
    w.on_nothing_changed(|| {
        later(|a| {
            let out = a.setup.state.nothing_changed();
            a.setup_after(out);
        })
    });
    w.on_heard_it(|| {
        later(|a| {
            a.setup.state.heard_it();
            a.setup_after(setup::Send::Nothing);
        })
    });
    w.on_toggle_autostart(|| later(|a| a.change_prefs(|p| p.autostart = !p.autostart)));
    w.on_done(|| later(|a| a.close_setup()));
    w.on_escape(|| {
        later(|a| {
            if matches!(a.setup.state.step, Step::Connecting | Step::Pair) {
                let out = a.setup.state.cancel();
                a.setup_after(out);
            } else {
                a.close_setup();
            }
        })
    });
    w.window().on_close_requested(|| {
        later(|a| a.setup.timer.stop());
        CloseRequestResponse::HideWindow
    });
    w.window().on_winit_window_event(|_, ev| {
        if let WindowEvent::MouseWheel { delta, .. } = ev {
            let lines = match *delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
            };
            later(move |a| a.setup_wheel(lines));
        }
        crate::post_show_soon();
        EventResult::Propagate
    });
}

impl App {
    /// Called from `post_show` until both windows are ready.
    pub(crate) fn finish_normal(&mut self) {
        if self.settings_win.finish(&self.settings, self.dark) {
            self.settings.invoke_focus_start();
        }
        if self.setup_win.finish(&self.setup_window, self.dark) {
            self.setup_window.invoke_focus_step();
        }
    }

    // -----------------------------------------------------------------------------------------
    // Settings

    pub(crate) fn open_settings(&mut self) {
        log(|| "open settings".into());
        // Settings is for the speaker the panel shows (a row may have been chosen).
        let target = self.shown_key();
        self.hide_panel();
        if !self.settings_win.showing() || target != self.set.fields.key {
            self.set.recording = 0;
            self.set.confirm_forget = false;
            self.set.picked = false;
            self.settings_load(target);
        }
        // Open first: `settings_refresh` skips a window that was never started, and the first
        // open would otherwise show the empty defaults until the next speaker event.
        self.settings_win.open(&self.settings, SETTINGS_W, SETTINGS_H);
        self.settings_refresh();
        if self.settings_win.hwnd.is_some() {
            self.settings.invoke_focus_start();
        }
    }

    /// Field texts from the stored preferences for `key` (else the picked speaker), on open or
    /// when the speaker changed.
    fn settings_load(&mut self, key: Option<SpeakerKey>) {
        let s =
            key.and_then(|k| self.speakers.iter().find(|s| s.key == k)).or_else(|| self.default_speaker());
        let f = settings::fields(s, &self.prefs);
        self.settings.invoke_set_name(f.name.as_str().into());
        self.settings.invoke_set_limit(f.limit.as_str().into());
        let rows: Vec<InputFieldView> = f
            .inputs
            .iter()
            .map(|i| InputFieldView { label: i.label.as_str().into(), text: i.text.as_str().into() })
            .collect();
        self.settings_inputs.set_vec(rows);
        self.set.fields = f;
    }

    /// Preferences from the agent that we didn't just write (first load, or another client's
    /// change): open Settings fields that nobody is typing in follow them.
    pub(crate) fn settings_prefs_arrived(&mut self) {
        // Opened before the preferences said which speaker is picked: show that one.
        if self.settings_win.showing()
            && self.set.edit.is_none()
            && !self.set.picked
            && self.set.fields.key.is_some()
            && self.default_speaker().map(|d| &d.key) != self.set.fields.key.as_ref()
        {
            self.settings_load(self.default_speaker().map(|d| d.key.clone()));
            self.settings_refresh();
            return;
        }
        if self.settings_win.showing()
            && self.set.edit.is_none()
            && settings::fields(self.settings_speaker(), &self.prefs) != self.set.fields
        {
            self.settings_load(self.set.fields.key.clone());
        }
    }

    /// Everything but the field texts. Cheap; called from `refresh`.
    pub(crate) fn settings_refresh(&mut self) {
        if !self.settings_win.started {
            return;
        }
        // Its speaker was forgotten, or the first one was added: show the picked one.
        if self.settings_win.showing()
            && self.settings_speaker().is_none()
            && (self.set.fields.key.is_some() || !self.speakers.is_empty())
        {
            self.set.confirm_forget = false;
            self.settings_load(None);
        }
        let s = self.settings_speaker();
        let default = self.default_speaker().map(|d| d.key.clone());
        let label = |k: &Option<String>| k.as_deref().map(settings::shortcut_label).unwrap_or_default();
        let v = SettingsView {
            has_speaker: s.is_some(),
            many: self.speakers.len() > 1,
            about: s.map(settings::about).unwrap_or_default().into(),
            picked_name: self.default_speaker().map(|d| d.name.as_str()).unwrap_or_default().into(),
            speaker_name: s.map(|s| s.name.as_str()).unwrap_or_default().into(),
            max: i32::from(self.set.fields.max),
            wheel: self.prefs.wheel,
            autostart: self.prefs.autostart,
            theme: match self.prefs.theme {
                Theme::Light => 1,
                Theme::Dark => 2,
                _ => 0,
            },
            louder: label(&self.prefs.hotkeys.louder).into(),
            quieter: label(&self.prefs.hotkeys.quieter).into(),
            recording: self.set.recording,
            hint: self.set.hint.into(),
            confirm_forget: self.set.confirm_forget,
        };
        let tabs: Vec<SpeakerTab> = self
            .speakers
            .iter()
            .map(|t| SpeakerTab {
                name: t.name.as_str().into(),
                chosen: s.is_some_and(|s| s.key == t.key),
                picked: Some(&t.key) == default.as_ref(),
            })
            .collect();
        if self.settings_tabs.iter().ne(tabs.iter().cloned()) {
            self.settings_tabs.set_vec(tabs);
        }
        if self.settings.get_view() != v {
            self.settings.set_view(v);
        }
    }

    /// A speaker tab: what was typed goes to the speaker it was typed for, then the fields load.
    fn settings_pick(&mut self, i: usize) {
        let Some(key) = self.speakers.get(i).map(|s| s.key.clone()) else { return };
        if self.set.fields.key.as_ref() == Some(&key) {
            return;
        }
        self.apply_edit();
        self.set.recording = 0;
        self.set.confirm_forget = false;
        self.set.picked = true;
        self.settings_load(Some(key));
        self.settings_refresh();
        self.settings.invoke_focus_start();
    }

    fn settings_speaker(&self) -> Option<&SpeakerSnapshot> {
        let key = self.set.fields.key.as_ref()?;
        self.speakers.iter().find(|s| &s.key == key)
    }

    fn settings_edit(&mut self, e: Edit, done: bool) {
        let typed = self.set.edit.as_ref().is_some_and(|old| old.same_field(&e));
        if self.set.edit.as_ref().is_some_and(|old| !old.same_field(&e)) {
            self.apply_edit();
        }
        if done {
            // Enter or leaving a field saves only what was typed there since the last save. A
            // field left untouched never writes: its text may predate the stored preferences
            // (Settings opened before they loaded), and writing it would undo them.
            if typed {
                self.set.edit = Some(e.clone());
                self.apply_edit();
            }
            self.normalize_field(&e);
        } else {
            self.set.edit = Some(e.clone());
            self.set.edit_timer.start(TimerMode::SingleShot, EDIT_AFTER, || {
                crate::with(|a| a.apply_edit());
            });
        }
    }

    /// Applies the edit still waiting, if any.
    fn apply_edit(&mut self) {
        self.set.edit_timer.stop();
        let Some(e) = self.set.edit.take() else { return };
        let Some(s) = self.settings_speaker().cloned() else { return };
        let next = match &e {
            Edit::Name(t) => settings::with_name(&self.prefs, &s, t),
            Edit::Limit(t) => settings::with_limit(&self.prefs, &s, t),
            Edit::Input(src, t) => settings::with_input(&self.prefs, &s.key, *src, t),
        };
        if let Some(p) = next {
            self.write_prefs(p);
        }
    }

    /// After Enter or leaving a field: show what is stored (a cleared name shows the model's,
    /// an unusable limit goes back).
    fn normalize_field(&mut self, e: &Edit) {
        let f = settings::fields(self.settings_speaker(), &self.prefs);
        match e {
            Edit::Name(t) if t.trim().is_empty() => self.settings.invoke_set_name(f.name.as_str().into()),
            Edit::Limit(t) if t.trim() != f.limit => self.settings.invoke_set_limit(f.limit.as_str().into()),
            _ => {}
        }
    }

    fn shortcut_key(&mut self, which: i32, r: Recorded) {
        if self.set.recording != which {
            return;
        }
        match r {
            Recorded::Wait(h) => self.set.hint = if h.is_empty() { settings::RECORD_HINT } else { h },
            Recorded::Cancel => self.set.recording = 0,
            Recorded::Clear => {
                self.set.recording = 0;
                self.change_prefs(|p| *hotkey(p, which) = None);
            }
            Recorded::Set(k) => {
                let other = if which == 1 { &self.prefs.hotkeys.quieter } else { &self.prefs.hotkeys.louder };
                if other.as_deref() == Some(k.as_str()) {
                    self.set.hint = if which == 1 {
                        "That's already the Quieter shortcut."
                    } else {
                        "That's already the Louder shortcut."
                    };
                } else {
                    self.set.recording = 0;
                    self.change_prefs(move |p| *hotkey(p, which) = Some(k));
                }
            }
        }
        self.settings_refresh();
    }

    fn forget_answer(&mut self, yes: bool) {
        self.set.confirm_forget = false;
        if yes && let Some(key) = self.set.fields.key.clone() {
            self.set.edit = None;
            self.simple(Command::Forget { speaker: key });
        }
        self.settings_refresh();
    }

    pub(crate) fn change_prefs(&mut self, f: impl FnOnce(&mut Preferences)) {
        let mut p = self.prefs.clone();
        f(&mut p);
        if p != self.prefs {
            self.write_prefs(p);
        }
    }

    /// Replaces the preferences: shown at once, sent through the ordered lane (latest wins).
    /// Preference events are skipped while writes are out; the last reply is the stored result.
    fn write_prefs(&mut self, p: Preferences) {
        if let Err(e) = p.validate() {
            log(|| format!("preferences not sent: {e}"));
            return;
        }
        self.prefs = p.clone();
        self.prefs_in_flight += 1;
        self.apply_colors();
        self.snapshot_changed();
        self.prefs_lane.send(
            Command::SetPreferences { preferences: p },
            Box::new(|r| from_thread(move |a| a.prefs_done(r))),
        );
    }

    fn prefs_done(&mut self, r: Result<Outcome, String>) {
        self.prefs_in_flight = self.prefs_in_flight.saturating_sub(1);
        if self.prefs_in_flight > 0 {
            return;
        }
        match r {
            Ok(Outcome::Ok(d)) if d.preferences.is_some() => {
                if let Some(p) = d.preferences {
                    self.set_prefs(p);
                }
            }
            other => {
                log(|| format!("preferences not stored: {other:?}"));
                self.load_prefs();
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // First-time setup

    pub(crate) fn open_setup(&mut self) {
        log(|| "open setup".into());
        self.hide_panel();
        if !self.setup_win.showing() {
            self.setup.state.restart();
            self.setup.paired_out = false;
            self.setup_after(setup::Send::Nothing);
        }
        self.setup_win.open(&self.setup_window, SETUP_W, SETUP_H);
        // The refresh above skipped a window that was never started (first open).
        self.setup_refresh();
        if self.setup_win.hwnd.is_some() {
            self.setup_window.invoke_focus_step();
        }
    }

    fn close_setup(&mut self) {
        self.setup.timer.stop();
        let _ = self.setup_window.hide();
    }

    /// Sends what a setup step asked for, asks for the paired list when it should, and redraws.
    fn setup_after(&mut self, out: setup::Send) {
        match out {
            setup::Send::Nothing => {}
            setup::Send::Add(device) => {
                self.setup.timer.start(TimerMode::Repeated, Duration::from_secs(1), || {
                    crate::with(|a| {
                        let out = a.setup.state.tick(Instant::now());
                        a.setup_after(out);
                    });
                });
                agent::request(
                    &self.pipe,
                    Command::Add { device, name: None },
                    Box::new(|r| {
                        from_thread(move |a| {
                            let out = match r {
                                Ok(Outcome::Ok(d)) => match d.speakers.into_iter().next() {
                                    Some(s) => {
                                        a.update_speaker(s.clone());
                                        a.setup.state.added(&s, Instant::now())
                                    }
                                    None => {
                                        a.setup.state.add_failed();
                                        setup::Send::Nothing
                                    }
                                },
                                _ => {
                                    a.setup.state.add_failed();
                                    setup::Send::Nothing
                                }
                            };
                            a.setup_after(out);
                        })
                    }),
                );
            }
            setup::Send::Pair => {
                agent::request(
                    &self.pipe,
                    Command::Pair,
                    Box::new(|r| {
                        from_thread(move |a| {
                            let out = match r {
                                Ok(Outcome::Ok(d)) => match d.paired.and_then(|p| p.into_iter().next()) {
                                    Some(p) => a.setup.state.paired_new(p, Instant::now()),
                                    None => {
                                        a.setup
                                            .state
                                            .pair_failed("Windows didn't pair it. Try again.".into());
                                        setup::Send::Nothing
                                    }
                                },
                                Ok(Outcome::Error(e)) => {
                                    a.setup.state.pair_failed(e.message);
                                    setup::Send::Nothing
                                }
                                Err(e) => {
                                    a.setup.state.pair_failed(format!("Couldn't reach Detent: {e}"));
                                    setup::Send::Nothing
                                }
                            };
                            a.setup_after(out);
                        })
                    }),
                );
            }
            setup::Send::PairCancel => agent::request(&self.pipe, Command::PairCancel, Box::new(|_| {})),
            setup::Send::Forget(key) => {
                // List it again only once it's gone.
                self.setup.paired_out = true;
                agent::request(
                    &self.pipe,
                    Command::Forget { speaker: key },
                    Box::new(|_| {
                        from_thread(|a| {
                            a.setup.paired_out = false;
                            a.setup_after(setup::Send::Nothing);
                        })
                    }),
                );
            }
        }
        if self.setup.state.looking && !self.setup.paired_out {
            self.setup.paired_out = true;
            agent::request(
                &self.pipe,
                Command::Paired,
                Box::new(|r| {
                    from_thread(move |a| {
                        a.setup.paired_out = false;
                        let list = match r {
                            Ok(Outcome::Ok(d)) => d.paired.unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        a.setup.state.on_paired(list);
                        a.setup_refresh();
                    })
                }),
            );
        }
        if self.setup.state.step != Step::Connecting {
            self.setup.timer.stop();
        }
        self.setup_refresh();
    }

    /// A snapshot arrived: it may finish connecting.
    pub(crate) fn setup_snapshot(&mut self, s: &SpeakerSnapshot) {
        if self.setup.state.step == Step::Connecting {
            let out = self.setup.state.on_snapshot(s, Instant::now());
            self.setup_after(out);
        }
    }

    pub(crate) fn setup_refresh(&mut self) {
        if !self.setup_win.started {
            return;
        }
        let st = &self.setup.state;
        let snap = st.key.as_ref().and_then(|k| self.speakers.iter().find(|s| &s.key == k));
        let vol = snap.and_then(|s| s.volume.as_ref());
        let v = SetupView {
            step: match st.step {
                Step::Pick => SetupStep::Pick,
                Step::Pair => SetupStep::Pairing,
                Step::Connecting => SetupStep::Connecting,
                Step::Test => SetupStep::Test,
                Step::Reach => SetupStep::Reach,
            },
            message: st.message.as_str().into(),
            looking: st.looking,
            name: st.name.as_str().into(),
            level: vol.map(|v| i32::from(v.value)).unwrap_or(0),
            limit: snap
                .map(|s| i32::from(s.volume_limit.unwrap_or(31).min(s.volume_max.unwrap_or(31))))
                .unwrap_or(31),
            confirmed: snap.is_some_and(|s| s.link.state == LinkState::Held)
                && vol.is_some_and(|v| v.live && !v.pending),
            knob_notch: view::notch(10, 31).into(),
            ring_notch: view::notch(0, 31).into(),
            autostart: self.prefs.autostart,
            clock: md_windows::clock::local_time_in(0).unwrap_or_default().into(),
        };
        let rows: Vec<PairedRow> = st
            .paired
            .iter()
            .enumerate()
            .map(|(i, p)| PairedRow { name: p.name.as_str().into(), selected: i == st.selected })
            .collect();
        let step = st.step;
        let selected = st.selected as i32;
        if self.setup_rows.iter().ne(rows.iter().cloned()) {
            self.setup_rows.set_vec(rows);
        }
        self.setup_window.set_selected(selected);
        if self.setup_window.get_view() != v {
            self.setup_window.set_view(v);
        }
        if step != self.setup.last_step {
            self.setup.last_step = step;
            self.setup.wheel = 0.0;
            self.setup_window.invoke_focus_step();
        }
    }

    fn setup_wheel(&mut self, lines: f32) {
        if self.setup.state.step != Step::Test {
            return;
        }
        self.setup.wheel += lines;
        let steps = self.setup.wheel.trunc();
        self.setup.wheel -= steps;
        if steps != 0.0 {
            self.setup_nudge(steps as i32);
        }
    }

    fn setup_nudge(&mut self, d: i32) {
        let Some(key) = self.setup.state.key.clone() else { return };
        if self.setup.state.step != Step::Test {
            return;
        }
        let change = VolumeChange::By(d.clamp(-31, 31) as i16);
        self.simple(Command::Volume { speaker: Some(key), change, force: false, clamp: true });
    }
}

fn hotkey(p: &mut Preferences, which: i32) -> &mut Option<String> {
    if which == 1 { &mut p.hotkeys.louder } else { &mut p.hotkeys.quieter }
}
