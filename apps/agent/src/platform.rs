//! Agent glue around the command service: runtime-state persistence, the tray icon and the
//! add-speaker helpers. Holds no speaker logic: the tray is a client like any other (ADR 0011).

use crate::config::Preferences;
use crate::config::{self, RuntimeState, SpeakerRuntime};
use crate::gui::Gui;
use crate::manage::Manager;
use md_core::service::CommandService;
use md_core::state::StateStore;
use md_protocol::{
    Command, Event, GuiView, LinkState, Source, SpeakerKey, SpeakerSnapshot, VolumeChange, WaitReason,
};
use md_windows::tray::{Hotkey, Icon, Tray, TrayAction, TrayChoice, TrayConfig, TrayStatus, local_time_in};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

// ---------------------------------------------------------------------------------------------
// state.toml: the paused flag and timed-release expiry survive restarts (ADR 0006, 0013)

/// What a snapshot means for `state.toml`.
fn runtime_of(s: &SpeakerSnapshot, now: u64) -> SpeakerRuntime {
    let released = s.link.state == LinkState::Released;
    SpeakerRuntime { released, release_until: s.link.resume_in_secs.filter(|_| released).map(|r| now + r) }
}

/// Equal for persistence: the expiry is recomputed from a rounded relative time, so allow a
/// little drift instead of rewriting the file on every event.
fn same(a: &SpeakerRuntime, b: &SpeakerRuntime) -> bool {
    a.released == b.released
        && match (a.release_until, b.release_until) {
            (Some(x), Some(y)) => x.abs_diff(y) <= 2,
            (x, y) => x == y,
        }
}

/// Writes `state.toml` whenever a speaker's paused state changes. Abort it before shutdown.
pub fn persist_state(store: StateStore, dir: PathBuf, mut state: RuntimeState) -> JoinHandle<()> {
    let mut rx = store.subscribe();
    tokio::spawn(async move {
        loop {
            let changed: Vec<SpeakerSnapshot> = match rx.recv().await {
                Ok(Event::Speaker { speaker }) => vec![speaker],
                Ok(Event::SpeakerRemoved { speaker }) => {
                    if state.speakers.remove(speaker.as_str()).is_some()
                        && let Err(e) = state.save(&dir)
                    {
                        warn!("saving state.toml: {e:#}");
                    }
                    continue;
                }
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => store.all(),
                Err(RecvError::Closed) => return,
            };
            let now = config::now_unix();
            let mut dirty = false;
            for s in changed {
                let new = runtime_of(&s, now);
                let old = state.speakers.get(s.key.as_str()).copied().unwrap_or_default();
                if !same(&old, &new) {
                    if new == SpeakerRuntime::default() {
                        state.speakers.remove(s.key.as_str());
                    } else {
                        state.speakers.insert(s.key.to_string(), new);
                    }
                    dirty = true;
                }
            }
            if dirty && let Err(e) = state.save(&dir) {
                warn!("saving state.toml: {e:#}");
            }
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Tray (placeholder visuals; Phase 3 designs the real ones)

/// How the tray names an input (the speaker's own labels, spec § 9).
fn input_label(s: Source) -> String {
    match s {
        Source::Aux => "AUX".into(),
        Source::Rca => "RCA".into(),
        Source::Bluetooth => "Bluetooth".into(),
        Source::Hdmi => "HDMI".into(),
        other => other.name().to_uppercase(),
    }
}

/// Tray view of the picked speaker (spec § 6). `number`: show the level as digits (the wheel
/// turned while the app isn't running). `until` formats a timed release's end as a clock time.
pub fn tray_status(
    primary: Option<&SpeakerSnapshot>,
    others: &[SpeakerSnapshot],
    number: bool,
    until: impl Fn(u64) -> Option<String>,
) -> TrayStatus {
    let Some(s) = primary else {
        let text = "Detent: no speaker yet".to_string();
        return TrayStatus {
            icon: Icon::Released,
            tooltip: text.clone(),
            status_lines: vec![text],
            choices: Vec::new(),
            released: false,
            has_speakers: false,
        };
    };
    let level = s.volume.as_ref().map_or(0, |v| v.value);
    let digits = |icon| if number { Icon::Number(level) } else { icon };
    let icon = match (s.link.state, s.link.reason) {
        (LinkState::Held, _) => digits(Icon::Connected(level)),
        (LinkState::Waiting, Some(WaitReason::InUse)) => digits(Icon::InUse),
        (LinkState::Waiting, Some(WaitReason::NotSeen)) => digits(Icon::NotFound),
        (LinkState::Released, _) => Icon::Released,
        _ => digits(Icon::Connecting(level)),
    };
    // With more than one speaker: the picked one (the wheel's) first and marked in the tooltip;
    // in the menu every speaker is a choice, the picked one with the radio mark.
    let many = !others.is_empty();
    let mark = if many { "● " } else { "" };
    let mut tooltip = format!("{mark}{}: {}", s.name, state_text(s, &until));
    for o in others {
        tooltip.push_str(&format!("\n{}: {}", o.name, state_text(o, &until)));
    }
    let choice = |x: &SpeakerSnapshot, picked| TrayChoice {
        line: menu_line(x, &until),
        key: x.key.as_str().to_string(),
        picked,
    };
    let choices = if many {
        std::iter::once(choice(s, true)).chain(others.iter().map(|o| choice(o, false))).collect()
    } else {
        Vec::new()
    };
    TrayStatus {
        icon,
        tooltip,
        status_lines: vec![menu_line(s, &until)],
        choices,
        released: s.link.state == LinkState::Released,
        has_speakers: true,
    }
}

/// "7 of 31", "connecting", "released until 10:12 pm", …
fn state_text(s: &SpeakerSnapshot, until: &impl Fn(u64) -> Option<String>) -> String {
    let level = s.volume.as_ref().map_or(0, |v| v.value);
    let max = s.volume_max.unwrap_or(31);
    match (s.link.state, s.link.reason) {
        (LinkState::Held, _) => format!("{level} of {max}"),
        (LinkState::Waiting, Some(WaitReason::InUse)) => "in use by another device".into(),
        (LinkState::Waiting, Some(WaitReason::NotSeen)) => "can't find it, still looking".into(),
        (LinkState::Released, _) => match s.link.resume_in_secs.and_then(until) {
            Some(t) => format!("released until {t}"),
            None => "released".into(),
        },
        _ => "connecting".into(),
    }
}

/// A menu line: the state plus the input while held.
fn menu_line(s: &SpeakerSnapshot, until: &impl Fn(u64) -> Option<String>) -> String {
    let line = format!("{}: {}", s.name, state_text(s, until));
    match (&s.source, s.link.state) {
        (Some(src), LinkState::Held) => format!("{line}, {}", input_label(src.value)),
        _ => line,
    }
}

/// The tray's view of every speaker: the picked one drives the icon.
fn status_of(svc: &CommandService, number: bool) -> TrayStatus {
    let picked = svc.default_key();
    let all = svc.store().all();
    // None picked yet (several speakers, no stored pick): show the first, mark none.
    let primary = picked.as_ref().and_then(|k| all.iter().find(|s| &s.key == k)).or(all.first());
    let others: Vec<SpeakerSnapshot> =
        all.iter().filter(|s| Some(&s.key) != primary.map(|p| &p.key)).cloned().collect();
    let mut status = tray_status(primary, &others, number, local_time_in);
    // The menu keeps one order (as stored) so picking moves only the radio mark.
    status.choices.sort_by_key(|c| all.iter().position(|s| s.key.as_str() == c.key));
    if picked.is_none() {
        status.choices.iter_mut().for_each(|c| c.picked = false);
        status.tooltip = status.tooltip.trim_start_matches("● ").to_string();
    }
    status
}

/// Wheel and shortcut options from the preferences. A shortcut that doesn't parse is left out.
pub fn tray_config(p: &Preferences) -> TrayConfig {
    let parse = |k: &Option<String>| {
        k.as_deref().and_then(|t| Hotkey::parse(t).map_err(|e| warn!("shortcut ignored: {e}")).ok())
    };
    TrayConfig { wheel: p.wheel, louder: parse(&p.hotkeys.louder), quieter: parse(&p.hotkeys.quieter) }
}

/// How long the number icon stays after the last wheel click (spec § 6).
const NUMBER_FOR: Duration = Duration::from_secs(2);

/// Shows the tray icon, keeps it current and turns its actions into commands.
pub fn start_tray(
    service: Arc<CommandService>,
    manager: Arc<Manager>,
    gui: Arc<Gui>,
    prefs: &Preferences,
    quit: UnboundedSender<()>,
) -> std::io::Result<Tray> {
    let (tx, mut actions) = tokio::sync::mpsc::unbounded_channel();
    let (bump_tx, mut bump) = tokio::sync::mpsc::unbounded_channel::<()>();
    let tray = Tray::start(tx, status_of(&service, false), tray_config(prefs))?;

    // Actions → commands (same command service as every other client).
    let svc = service.clone();
    tokio::spawn(async move {
        while let Some(action) = actions.recv().await {
            match action {
                TrayAction::Open | TrayAction::Settings => {
                    let view =
                        if matches!(action, TrayAction::Open) { GuiView::Panel } else { GuiView::Settings };
                    if let Err(e) = gui.open(view) {
                        info!("open: {e}");
                    }
                }
                TrayAction::Release(_) | TrayAction::Resume => {
                    for s in svc.store().all() {
                        let speaker = Some(s.key);
                        let cmd = match &action {
                            TrayAction::Release(d) => {
                                Command::Release { speaker, for_secs: d.map(|d| d.as_secs()) }
                            }
                            _ => Command::Resume { speaker },
                        };
                        if let Err(e) = svc.execute(cmd).await {
                            warn!("tray {action:?}: {}", e.message);
                        }
                    }
                }
                // A speaker line in the menu: it becomes the picked speaker (stored, announced).
                TrayAction::Pick(key) => {
                    let Ok(key) = SpeakerKey::new(key) else { continue };
                    pick(&manager, key).await;
                }
                // Awaited, so wheel clicks after the press go to the new speaker.
                TrayAction::Next { anchor } => {
                    let keys: Vec<_> = svc.store().all().into_iter().map(|s| s.key).collect();
                    let Some(key) = next_speaker(&keys, svc.default_key().as_ref()) else { continue };
                    if pick(&manager, key.clone()).await {
                        show_level(&svc, &gui, &bump_tx, key, 0, anchor);
                    }
                }
                TrayAction::Wheel { steps, anchor } => wheel(&svc, &gui, &bump_tx, steps, anchor),
                TrayAction::Shortcut { steps } => wheel(&svc, &gui, &bump_tx, steps, None),
                TrayAction::Quit => {
                    let _ = quit.send(());
                }
            }
        }
    });

    // State → icon (`update` skips unchanged states); preferences → wheel, shortcuts, pick.
    let mut rx = service.store().subscribe();
    let view = tray.handle();
    tokio::spawn(async move {
        let mut number_until: Option<Instant> = None;
        loop {
            let number_wait = async {
                match number_until {
                    Some(t) => tokio::time::sleep_until(t.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                ev = rx.recv() => match ev {
                    // Also redraw: the picked speaker may have changed.
                    Ok(Event::Preferences { preferences }) => view.configure(tray_config(&preferences)),
                    Ok(Event::Speaker { .. } | Event::SpeakerRemoved { .. }) | Err(RecvError::Lagged(_)) => {}
                    Ok(_) => continue,
                    Err(RecvError::Closed) => return,
                },
                Some(()) = bump.recv() => number_until = Some(Instant::now() + NUMBER_FOR),
                () = number_wait => number_until = None,
            }
            let number = number_until.is_some_and(|t| t > Instant::now());
            view.update(status_of(&service, number));
        }
    });
    Ok(tray)
}

/// With several speakers one is always picked: the first (in the menu's order) when none is, or
/// when the stored one is gone. A single speaker needs no pick.
pub fn keep_one_picked(prefs: &mut Preferences, keys: &[SpeakerKey]) {
    if !prefs.default_speaker.as_ref().is_some_and(|k| keys.contains(k)) {
        prefs.default_speaker = keys.iter().min().filter(|_| keys.len() > 1).cloned();
    }
}

/// Makes `key` the picked speaker (stored, announced). False if that failed.
async fn pick(manager: &Manager, key: SpeakerKey) -> bool {
    let mut p = manager.preferences().await;
    if p.default_speaker.as_ref() == Some(&key) {
        return true;
    }
    p.default_speaker = Some(key);
    manager.set_preferences(p).await.inspect_err(|e| warn!("tray pick: {}", e.message)).is_ok()
}

/// The speaker after the picked one in the menu's order, around the end; the first if none is
/// picked. `None` with fewer than two speakers.
fn next_speaker(keys: &[SpeakerKey], picked: Option<&SpeakerKey>) -> Option<SpeakerKey> {
    if keys.len() < 2 {
        return None;
    }
    let at = picked.and_then(|p| keys.iter().position(|k| k == p));
    keys.get(at.map_or(0, |i| (i + 1) % keys.len())).cloned()
}

/// Shows the level by the icon: the GUI's readout, or digits in the icon while it isn't
/// running. `steps` 0: the speaker was just picked. Returns whether the speaker is released.
fn show_level(
    svc: &CommandService,
    gui: &Gui,
    bump: &UnboundedSender<()>,
    speaker: SpeakerKey,
    steps: i32,
    anchor: Option<md_protocol::ScreenRect>,
) -> bool {
    let released = svc.store().snapshot(&speaker).is_some_and(|s| s.link.state == LinkState::Released);
    if gui.is_running() {
        gui.notify(Event::Wheel { speaker, steps, anchor });
    } else if !released {
        let _ = bump.send(());
    }
    released
}

/// A wheel click or shortcut: one relative change for the picked speaker, trimmed at the cap
/// and never forced (spec § 7). While released nothing changes; the readout says how to resume.
fn wheel(
    svc: &Arc<CommandService>,
    gui: &Gui,
    bump: &UnboundedSender<()>,
    steps: i32,
    anchor: Option<md_protocol::ScreenRect>,
) {
    let Some(key) = svc.default_key() else { return };
    if show_level(svc, gui, bump, key.clone(), steps, anchor) {
        return;
    }
    let svc = svc.clone();
    let change = VolumeChange::By(steps.clamp(-31, 31) as i16);
    tokio::spawn(async move {
        let cmd = Command::Volume { speaker: Some(key), change, force: false, clamp: true };
        if let Err(e) = svc.execute(cmd).await {
            debug!("wheel: {}", e.message);
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Add speaker

/// Pairing new speakers is not in Phase 2C (it needs a fresh bond to verify; planned with the
/// Acton II work).
pub const PAIRING_HINT: &str = "To pair a new speaker, open Detent's setup and choose Pair new.";

const MODELS: [&str; 8] =
    ["woburn", "acton", "stanmore", "emberton", "middleton", "kilburn", "tufton", "marshall"];

pub fn looks_like_marshall(name: &str) -> bool {
    let n = name.to_lowercase();
    MODELS.iter().any(|m| n.contains(m))
}

/// `WOBURN III [LE]` → `woburn-iii`.
pub fn suggest_key(name: &str) -> String {
    let base = name.trim().trim_end_matches("[LE]").trim().to_lowercase();
    let slug: String = base.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let slug: Vec<&str> = slug.split('-').filter(|s| !s.is_empty()).collect();
    let mut key = slug.join("-");
    key.truncate(32);
    let key = key.trim_end_matches('-').to_string();
    if key.is_empty() { "speaker".into() } else { key }
}

#[cfg(test)]
mod tests {
    use super::*;
    use md_protocol::{Link, Origin, SpeakerKey, Value};

    fn snap(key: &str, state: LinkState) -> SpeakerSnapshot {
        let live = state == LinkState::Held;
        SpeakerSnapshot {
            key: SpeakerKey::new(key).unwrap(),
            name: key.into(),
            model: None,
            firmware: None,
            link: Link { state, reason: None, since_ms: 0, resume_in_secs: None },
            volume: Some(Value { value: 9, origin: Origin::Read, age_ms: 0, pending: false, live }),
            volume_max: Some(31),
            volume_limit: None,
            source: Some(Value { value: Source::Aux, origin: Origin::Read, age_ms: 0, pending: false, live }),
            sources: vec![],
        }
    }

    #[test]
    fn tray_view() {
        let none = |_: u64| None;
        let empty = tray_status(None, &[], false, none);
        assert_eq!((empty.icon, empty.has_speakers), (Icon::Released, false));
        let mut s = snap("living", LinkState::Held);
        let held = tray_status(Some(&s), &[], false, none);
        assert_eq!(held.icon, Icon::Connected(9));
        assert_eq!(held.tooltip, "living: 9 of 31");
        assert_eq!(held.status_lines, ["living: 9 of 31, AUX"]);
        assert!(held.choices.is_empty(), "one speaker: nothing to pick");
        // Two speakers: both are choices, the picked one first and marked.
        let mut desk = snap("desk", LinkState::Held);
        desk.volume_max = Some(32);
        let two = tray_status(Some(&s), std::slice::from_ref(&desk), false, none);
        let lines: Vec<_> = two.choices.iter().map(|c| (c.line.as_str(), c.key.as_str(), c.picked)).collect();
        assert_eq!(lines, [("living: 9 of 31, AUX", "living", true), ("desk: 9 of 32, AUX", "desk", false)]);
        assert_eq!(two.tooltip, "● living: 9 of 31\ndesk: 9 of 32");
        assert_eq!(tray_status(Some(&s), &[], true, none).icon, Icon::Number(9), "scrolling without the app");

        s.link = Link {
            state: LinkState::Waiting,
            reason: Some(WaitReason::NotSeen),
            since_ms: 0,
            resume_in_secs: None,
        };
        let lost = tray_status(Some(&s), &[], false, none);
        assert_eq!(
            (lost.icon, lost.tooltip.as_str()),
            (Icon::NotFound, "living: can't find it, still looking")
        );
        s.link.reason = Some(WaitReason::InUse);
        assert_eq!(tray_status(Some(&s), &[], false, none).tooltip, "living: in use by another device");
        s.link.reason = None;
        assert_eq!(tray_status(Some(&s), &[], false, none).icon, Icon::Connecting(9));

        s.link = Link { state: LinkState::Released, reason: None, since_ms: 0, resume_in_secs: Some(600) };
        let r = tray_status(Some(&s), &[], true, |_| Some("10:12 pm".into()));
        assert_eq!(
            (r.icon, r.tooltip.as_str(), r.released),
            (Icon::Released, "living: released until 10:12 pm", true)
        );
    }

    #[test]
    fn one_of_several_speakers_is_always_picked() {
        let keys = ["living", "desk"].map(|k| SpeakerKey::new(k).unwrap());
        let picked = |stored: Option<&str>, keys: &[SpeakerKey]| {
            let default_speaker = stored.map(|k| SpeakerKey::new(k).unwrap());
            let mut p = Preferences { default_speaker, ..Preferences::default() };
            keep_one_picked(&mut p, keys);
            p.default_speaker.map(|k| k.as_str().to_string())
        };
        assert_eq!(picked(None, &keys).as_deref(), Some("desk"), "first in the menu's order");
        assert_eq!(picked(Some("living"), &keys).as_deref(), Some("living"), "a pick stays");
        assert_eq!(picked(Some("gone"), &keys).as_deref(), Some("desk"));
        assert_eq!(picked(None, &keys[..1]), None);
    }

    #[test]
    fn next_speaker_goes_around() {
        let keys = ["a", "b", "c"].map(|k| SpeakerKey::new(k).unwrap());
        let [a, b, c] = &keys;
        assert_eq!(next_speaker(&keys, Some(a)).as_ref(), Some(b));
        assert_eq!(next_speaker(&keys, Some(c)).as_ref(), Some(a));
        assert_eq!(next_speaker(&keys, None).as_ref(), Some(a), "none picked yet");
        assert_eq!(next_speaker(&keys[..1], Some(a)), None, "nothing to switch to");
    }

    #[test]
    fn tray_config_from_preferences() {
        let mut p = Preferences::default();
        assert_eq!(tray_config(&p), TrayConfig { wheel: true, louder: None, quieter: None });
        p.wheel = false;
        p.hotkeys.louder = Some("ctrl+alt+up".into());
        p.hotkeys.quieter = Some("nonsense".into());
        let c = tray_config(&p);
        assert!(!c.wheel && c.louder.is_some() && c.quieter.is_none());
    }

    #[test]
    fn runtime_state_from_snapshots() {
        let mut s = snap("living", LinkState::Released);
        assert_eq!(runtime_of(&s, 100), SpeakerRuntime { released: true, release_until: None });
        s.link.resume_in_secs = Some(60);
        assert_eq!(runtime_of(&s, 100), SpeakerRuntime { released: true, release_until: Some(160) });
        assert!(same(&runtime_of(&s, 100), &runtime_of(&s, 101)), "a second of drift is not a change");
        assert_eq!(runtime_of(&snap("living", LinkState::Held), 100), SpeakerRuntime::default());
    }

    #[test]
    fn add_helpers() {
        assert_eq!(suggest_key("WOBURN III [LE]"), "woburn-iii");
        assert_eq!(suggest_key("  ??  "), "speaker");
        assert!(looks_like_marshall("ACTON II"));
        assert!(!looks_like_marshall("Xbox Wireless Controller"));
    }
}
