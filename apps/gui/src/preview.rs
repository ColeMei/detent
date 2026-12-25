//! `detent-gui --preview <dir>`: renders every panel, readout, Settings and setup state, light,
//! dark and in two contrast themes, to PNG files, with no agent. For checking the look against `design/reference/` without hardware.
//! The windows are shown far off screen and never take focus.

use crate::ui::{
    InputFieldView, PairedRow, Panel, Readout, Settings, SettingsView, Setup, SetupStep, SetupView,
    SpeakerTab, Theme,
};
use crate::view::{self, Local, sample};
use crate::{accent, input_views, other_views, panel_view, readout_view, set_theme};
use md_protocol::{LinkState, Preferences, Source, WaitReason};
use slint::{ComponentHandle, ModelRc, PhysicalPosition, Timer, VecModel};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Light and dark, and two Windows contrast themes (Aquatic is dark, Desert light).
#[derive(Debug, Clone, Copy)]
enum Look {
    Light,
    Dark,
    Aquatic,
    Desert,
}

const LOOKS: [Look; 4] = [Look::Light, Look::Dark, Look::Aquatic, Look::Desert];

impl Look {
    fn name(self) -> &'static str {
        match self {
            Look::Light => "light",
            Look::Dark => "dark",
            Look::Aquatic => "contrast-aquatic",
            Look::Desert => "contrast-desert",
        }
    }

    fn apply(self, g: Theme<'_>) {
        let c = |window, window_text, highlight, highlight_text, gray_text, link| crate::win::Contrast {
            window,
            window_text,
            button: window,
            highlight,
            highlight_text,
            gray_text,
            link,
        };
        let (dark, contrast) = match self {
            Look::Light => (false, None),
            Look::Dark => (true, None),
            Look::Aquatic => (
                true,
                Some(c(
                    [32, 32, 32],
                    [255, 255, 255],
                    [142, 227, 240],
                    [38, 59, 80],
                    [166, 166, 166],
                    [117, 233, 252],
                )),
            ),
            Look::Desert => (
                false,
                Some(c(
                    [255, 250, 239],
                    [61, 61, 61],
                    [144, 57, 9],
                    [255, 245, 227],
                    [103, 103, 103],
                    [28, 94, 117],
                )),
            ),
        };
        let mut t = accent::accent_tokens(None, dark);
        if let Some(c) = contrast {
            (t.accent, t.on_accent, t.accent_text) = (c.highlight, c.highlight_text, c.link);
        }
        crate::set_contrast(&g, contrast);
        set_theme(g, dark, t);
    }
}

struct Case {
    name: &'static str,
    speaker: Option<md_protocol::SpeakerSnapshot>,
    local: Local,
}

/// The Acton II as the agent reports it (0-32).
fn acton(state: LinkState, volume: u8) -> md_protocol::SpeakerSnapshot {
    let mut s = sample(state, None, volume);
    s.key = md_protocol::SpeakerKey::new("acton-ii").expect("valid key");
    s.name = "Desk".into();
    s.volume_max = Some(32);
    s.sources = vec![Source::Bluetooth, Source::Aux];
    s
}

/// A panel case, the other speakers as rows, and whether the main one was chosen from a row.
type Multi = (Case, Vec<md_protocol::SpeakerSnapshot>, bool);

/// Two speakers (spec §9 "Second speaker").
fn multi_cases() -> Vec<Multi> {
    let held = |v| sample(LinkState::Held, None, v);
    let confirmed = |v| Local { confirmed: Some(v), ..Local::default() };
    vec![
        (
            Case { name: "two-speakers", speaker: Some(held(14)), local: confirmed(14) },
            vec![acton(LinkState::Held, 13)],
            false,
        ),
        (
            Case {
                name: "two-speakers-acton",
                speaker: Some(acton(LinkState::Held, 32)),
                local: confirmed(32),
            },
            vec![held(14)],
            true,
        ),
        (
            Case { name: "two-speakers-other-waiting", speaker: Some(held(14)), local: confirmed(14) },
            vec![{
                let mut a = acton(LinkState::Waiting, 13);
                a.link.reason = Some(WaitReason::NotSeen);
                a
            }],
            false,
        ),
    ]
}

fn cases() -> Vec<Case> {
    let now = Instant::now();
    let held = |v| sample(LinkState::Held, None, v);
    let confirmed = |v| Local { confirmed: Some(v), ..Local::default() };
    let mut limit = held(18);
    limit.volume_limit = Some(24);
    let mut pending = held(16);
    if let Some(v) = pending.volume.as_mut() {
        v.pending = true;
    }
    let mut released_timed = sample(LinkState::Released, None, 14);
    released_timed.link.resume_in_secs = Some(1800);
    let mut bluetooth = held(14);
    if let Some(v) = bluetooth.source.as_mut() {
        v.value = Source::Bluetooth;
    }
    vec![
        Case { name: "held", speaker: Some(held(14)), local: confirmed(14) },
        Case { name: "held-limit", speaker: Some(limit), local: confirmed(18) },
        Case { name: "pending", speaker: Some(pending), local: confirmed(14) },
        Case {
            name: "big-jump",
            speaker: Some(held(14)),
            local: Local { big_jump: Some((25, now)), ..confirmed(14) },
        },
        Case {
            name: "switching",
            speaker: Some(held(14)),
            local: Local { switching: Some((Source::Bluetooth, Some(Source::Aux))), ..confirmed(14) },
        },
        Case {
            name: "on-bluetooth",
            speaker: Some(bluetooth),
            local: Local { bluetooth_hint_until: Some(now + Duration::from_secs(60)), ..confirmed(14) },
        },
        Case {
            name: "refused",
            speaker: Some(held(14)),
            local: Local {
                refused: Some(view::Retry { change: md_protocol::VolumeChange::Set(16), force: false }),
                ..confirmed(14)
            },
        },
        Case {
            name: "choosing-release",
            speaker: Some(held(14)),
            local: Local { choosing_release: true, ..confirmed(14) },
        },
        Case {
            name: "connecting",
            speaker: Some(sample(LinkState::Connecting, None, 14)),
            local: Local::default(),
        },
        Case {
            name: "connecting-waiting",
            speaker: Some(sample(LinkState::Connecting, None, 14)),
            local: Local { waiting: -4, ..Local::default() },
        },
        Case {
            name: "retrying",
            speaker: Some(sample(LinkState::Waiting, Some(WaitReason::Retrying), 14)),
            local: Local::default(),
        },
        Case {
            name: "in-use",
            speaker: Some(sample(LinkState::Waiting, Some(WaitReason::InUse), 14)),
            local: Local::default(),
        },
        Case {
            name: "not-seen",
            speaker: Some(sample(LinkState::Waiting, Some(WaitReason::NotSeen), 14)),
            local: Local::default(),
        },
        Case {
            name: "released",
            speaker: Some(sample(LinkState::Released, None, 14)),
            local: Local::default(),
        },
        Case { name: "released-timed", speaker: Some(released_timed), local: Local::default() },
        Case { name: "no-speaker", speaker: None, local: Local::default() },
    ]
}

/// A Settings or setup state.
enum Form {
    Settings(SettingsView, Vec<InputFieldView>, Vec<SpeakerTab>),
    Setup(SetupView, Vec<PairedRow>),
}

fn forms() -> Vec<(&'static str, Form)> {
    let s = SettingsView {
        has_speaker: true,
        many: false,
        about: "WOBURN III · firmware 8.2.4".into(),
        picked_name: "Woburn III".into(),
        speaker_name: "Woburn III".into(),
        max: 31,
        wheel: true,
        autostart: false,
        theme: 0,
        louder: "Ctrl+Alt+Up".into(),
        quieter: "".into(),
        recording: 0,
        hint: "".into(),
        confirm_forget: false,
    };
    let inputs = || {
        [("AUX", "This PC"), ("RCA", "iPad, wired"), ("HDMI", "TV"), ("Bluetooth", "iPad")]
            .map(|(l, t)| InputFieldView { label: l.into(), text: t.into() })
            .to_vec()
    };
    let acton_inputs = || {
        [("AUX", ""), ("Bluetooth", "")]
            .map(|(l, t)| InputFieldView { label: l.into(), text: t.into() })
            .to_vec()
    };
    let tab = |name: &str, chosen: bool, picked: bool| SpeakerTab { name: name.into(), chosen, picked };
    let two = |acton: bool| vec![tab("living room", !acton, true), tab("ACTON II", acton, false)];
    let many = SettingsView { many: true, picked_name: "living room".into(), ..s.clone() };
    let u = SetupView {
        step: SetupStep::Pick,
        message: "".into(),
        looking: false,
        name: "Woburn III".into(),
        level: 8,
        limit: 31,
        confirmed: true,
        knob_notch: view::notch(10, 31).into(),
        ring_notch: view::notch(0, 31).into(),
        autostart: false,
        clock: "9:42 pm".into(),
    };
    let one = || vec![PairedRow { name: "Woburn III".into(), selected: true }];
    vec![
        ("settings", Form::Settings(s.clone(), inputs(), Vec::new())),
        (
            "settings-two",
            Form::Settings(
                SettingsView { speaker_name: "living room".into(), ..many.clone() },
                inputs(),
                two(false),
            ),
        ),
        (
            "settings-two-acton",
            Form::Settings(
                SettingsView {
                    about: "ACTON II · firmware 7.1.9(230810)".into(),
                    speaker_name: "ACTON II".into(),
                    max: 32,
                    ..many.clone()
                },
                acton_inputs(),
                two(true),
            ),
        ),
        (
            "settings-recording",
            Form::Settings(
                SettingsView { recording: 2, hint: crate::settings::RECORD_HINT.into(), ..s.clone() },
                inputs(),
                Vec::new(),
            ),
        ),
        (
            "settings-forget",
            Form::Settings(SettingsView { confirm_forget: true, ..s.clone() }, inputs(), Vec::new()),
        ),
        (
            "settings-no-speaker",
            Form::Settings(
                SettingsView { has_speaker: false, theme: 2, ..s.clone() },
                Vec::new(),
                Vec::new(),
            ),
        ),
        ("setup-pick", Form::Setup(u.clone(), one())),
        (
            "setup-pick-failed",
            Form::Setup(
                SetupView { message: "Check that this is the speaker you can hear.".into(), ..u.clone() },
                one(),
            ),
        ),
        (
            "setup-pick-two",
            Form::Setup(
                u.clone(),
                vec![
                    PairedRow { name: "Woburn III".into(), selected: true },
                    PairedRow { name: "Acton III".into(), selected: false },
                ],
            ),
        ),
        ("setup-pick-none", Form::Setup(u.clone(), Vec::new())),
        ("setup-pairing", Form::Setup(SetupView { step: SetupStep::Pairing, ..u.clone() }, Vec::new())),
        ("setup-connecting", Form::Setup(SetupView { step: SetupStep::Connecting, ..u.clone() }, one())),
        ("setup-test", Form::Setup(SetupView { step: SetupStep::Test, ..u.clone() }, one())),
        ("setup-reach", Form::Setup(SetupView { step: SetupStep::Reach, ..u.clone() }, one())),
    ]
}

pub fn run(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let panel = Panel::new().expect("panel");
    let readout = Readout::new().expect("readout");
    let inputs = Rc::new(VecModel::default());
    panel.set_inputs(ModelRc::from(inputs.clone()));
    for w in [panel.window(), readout.window()] {
        w.set_position(PhysicalPosition::new(-30000, -30000));
    }
    let _ = panel.show();
    let _ = readout.show();
    let dir = dir.to_path_buf();
    let dir_for_forms = dir.clone();
    let panel_done = Rc::new(std::cell::Cell::new(false));
    let done = panel_done.clone();
    let mut prefs = Preferences::default();
    let key = sample(LinkState::Held, None, 0).key;
    let names = &mut prefs.speakers.entry(key).or_default().inputs;
    names.insert(Source::Aux, "This PC".into());
    names.insert(Source::Rca, "iPad, wired".into());
    names.insert(Source::Bluetooth, "iPad".into());
    let others_model = Rc::new(VecModel::default());
    panel.set_others(ModelRc::from(others_model.clone()));
    let all = || cases().into_iter().map(|c| (c, Vec::new(), false)).chain(multi_cases());
    let mut jobs: std::collections::VecDeque<(Look, Multi)> =
        LOOKS.into_iter().flat_map(|look| all().map(move |c| (look, c))).collect();
    let mut current: Option<(Look, Case)> = None;
    let (p, r) = (panel.as_weak(), readout.as_weak());
    // One state per tick: set it, then take the pictures on the next tick, once winit has
    // resized the readout for its message.
    let timer = Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), move || {
        let (Some(panel), Some(readout)) = (p.upgrade(), r.upgrade()) else { return };
        if let Some((look, c)) = current.take() {
            let theme = look.name();
            save(&panel.window().take_snapshot(), dir.join(format!("panel-{}-{theme}.png", c.name)));
            if c.speaker.is_some() {
                save(&readout.window().take_snapshot(), dir.join(format!("readout-{}-{theme}.png", c.name)));
            }
        }
        let Some((look, (c, others, _))) = jobs.pop_front() else {
            done.set(true);
            return;
        };
        look.apply(panel.global::<Theme>());
        look.apply(readout.global::<Theme>());
        let t =
            view::panel(c.speaker.as_ref(), &prefs, &c.local, Instant::now(), &|_| Some("10:12 pm".into()));
        panel.set_view(panel_view(&t));
        others_model.set_vec(other_views(&others.iter().collect::<Vec<_>>(), &prefs, Instant::now()));
        inputs.set_vec(input_views(&t));
        if let Some(s) = &c.speaker {
            let mut local = c.local.clone();
            local.tray_waiting = local.waiting;
            readout.set_view(readout_view(view::readout(s, &prefs, &local, Instant::now())));
        }
        current = Some((look, c));
    });
    let _forms = forms_timer(&dir_for_forms, panel_done);
    let _ = slint::run_event_loop_until_quit();
}

/// Settings and setup, once the panel ones are done (`panel_done`).
fn forms_timer(dir: &Path, panel_done: Rc<std::cell::Cell<bool>>) -> (Timer, Settings, Setup) {
    let settings = Settings::new().expect("settings");
    let setup = Setup::new().expect("setup");
    let inputs = Rc::new(VecModel::default());
    settings.set_inputs(ModelRc::from(inputs.clone()));
    let tabs = Rc::new(VecModel::default());
    settings.set_tabs(ModelRc::from(tabs.clone()));
    let rows = Rc::new(VecModel::default());
    setup.set_speakers(ModelRc::from(rows.clone()));
    for w in [settings.window(), setup.window()] {
        w.set_position(PhysicalPosition::new(-30000, -30000));
    }
    let _ = settings.show();
    let _ = setup.show();
    settings.invoke_set_name("Woburn III".into());
    settings.invoke_set_limit("24".into());
    let dir = dir.to_path_buf();
    let mut jobs: std::collections::VecDeque<(Look, &'static str, Form)> =
        LOOKS.into_iter().flat_map(|look| forms().into_iter().map(move |(n, f)| (look, n, f))).collect();
    let mut current: Option<(Look, &'static str, bool)> = None;
    let (sw, uw) = (settings.as_weak(), setup.as_weak());
    let timer = Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), move || {
        let (Some(settings), Some(setup)) = (sw.upgrade(), uw.upgrade()) else { return };
        if !panel_done.get() {
            return;
        }
        if let Some((look, name, is_settings)) = current.take() {
            let theme = look.name();
            let shot =
                if is_settings { settings.window().take_snapshot() } else { setup.window().take_snapshot() };
            save(&shot, dir.join(format!("{name}-{theme}.png")));
        }
        let Some((look, name, form)) = jobs.pop_front() else {
            let _ = slint::quit_event_loop();
            return;
        };
        look.apply(settings.global::<Theme>());
        look.apply(setup.global::<Theme>());
        let is_settings = matches!(form, Form::Settings(..));
        match form {
            Form::Settings(v, i, t) => {
                settings.set_view(v);
                inputs.set_vec(i);
                tabs.set_vec(t);
            }
            Form::Setup(v, r) => {
                setup.set_view(v);
                rows.set_vec(r);
            }
        }
        current = Some((look, name, is_settings));
    });
    (timer, settings, setup)
}

fn save(shot: &Result<slint::SharedPixelBuffer<slint::Rgba8Pixel>, slint::PlatformError>, path: PathBuf) {
    if let Ok(buf) = shot {
        let _ = std::fs::write(path, png(buf.width(), buf.height(), buf.as_bytes()));
    }
}

/// A minimal PNG encoder (RGBA8, stored deflate blocks): enough for previews, no dependency.
fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
    for row in rgba.chunks(w as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(b) = blocks.next() {
        z.push(u8::from(blocks.peek().is_none()));
        let n = b.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    for (kind, data) in [(b"IHDR", ihdr), (b"IDAT", z), (b"IEND", Vec::new())] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut chunk = kind.to_vec();
        chunk.extend_from_slice(&data);
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&crc32(&chunk).to_be_bytes());
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}
