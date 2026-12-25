//! What the panel and the readout show, worked out from the agent's snapshot and the GUI's own
//! short-lived state (a big jump waiting for confirmation, a change sent while connecting, an
//! input switch). Pure: no Slint, no Win32, so every state in design-spec §8 and §9 is tested.
//!
//! The rule behind every state (spec §3): accent fill only for what the speaker confirmed.

use md_protocol::{LinkState, Preferences, Source, SpeakerSnapshot, VolumeChange, WaitReason};
use std::time::{Duration, Instant};

/// A click or drag more than this far above the confirmed level asks first (spec §9).
pub const BIG_JUMP: i32 = 6;
/// An unconfirmed big jump is dropped after this long.
pub const BIG_JUMP_FOR: Duration = Duration::from_secs(8);
/// "On Bluetooth. If your iPad stays quiet, press play there." stays this long.
pub const BLUETOOTH_HINT_FOR: Duration = Duration::from_secs(6);
/// "The speaker didn't switch to RCA." stays this long.
pub const SWITCH_FAILED_FOR: Duration = Duration::from_secs(8);
/// A change the speaker confirms within this time never shows as "asked for": the last
/// confirmed level stays until the new one is confirmed, so quick scrolling steps from one
/// confirmed value to the next instead of flashing grey (writes take 120-260 ms).
pub const PENDING_GRACE: Duration = Duration::from_millis(350);
/// Own input that the speaker hasn't answered for this long turns grey (it really is slow).
pub const SLOW_AFTER: Duration = Duration::from_secs(1);
/// Own input (drag, wheel, keys) shows at once. Once nothing new has been
/// asked or answered for this long, it gives way to what the speaker confirmed.
pub const SETTLE_AFTER: Duration = Duration::from_secs(1);
/// Inputs in the order the panel and Settings show them. Bluetooth stays last: with four
/// inputs the panel gives the last button the extra width its label needs.
pub const INPUT_ORDER: [Source; 4] = [Source::Aux, Source::Rca, Source::Hdmi, Source::Bluetooth];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Held,
    Connecting,
    Retrying,
    InUse,
    NotSeen,
    Released,
}

pub fn phase(s: &SpeakerSnapshot) -> Phase {
    match (s.link.state, s.link.reason) {
        (LinkState::Held, _) => Phase::Held,
        (LinkState::Released, _) => Phase::Released,
        (_, Some(WaitReason::Retrying)) => Phase::Retrying,
        (LinkState::Waiting, Some(WaitReason::InUse)) => Phase::InUse,
        (LinkState::Waiting, Some(WaitReason::NotSeen)) => Phase::NotSeen,
        _ => Phase::Connecting,
    }
}

/// The GUI's own state next to the snapshot.
#[derive(Debug, Default, Clone)]
pub struct Local {
    /// Last level the speaker confirmed (held, live, not pending).
    pub confirmed: Option<u8>,
    /// A level asked for more than [`BIG_JUMP`] above the confirmed one, not sent yet.
    pub big_jump: Option<(u8, Instant)>,
    /// Relative changes sent from the panel while not held, not answered yet.
    pub waiting: i32,
    /// The latest absolute level sent from the level control while not held, not answered yet.
    pub asked: Option<u8>,
    /// Relative changes from the tray wheel while not held (the agent sends those).
    pub tray_waiting: i32,
    /// The last volume change the speaker didn't take, to try again.
    pub refused: Option<Retry>,
    /// Switching inputs: (to, from).
    pub switching: Option<(Source, Option<Source>)>,
    /// The agent has shown the switch as pending: from now on a settled other input means the
    /// switch failed (before that, the snapshot may still be from before the click).
    pub switch_seen: bool,
    /// A switch the speaker didn't make, said until then.
    pub switch_failed: Option<(Source, Instant)>,
    pub bluetooth_hint_until: Option<Instant>,
    /// The footer shows the release durations.
    pub choosing_release: bool,
    /// When the current pending volume change started (see [`PENDING_GRACE`]).
    pub pending_since: Option<Instant>,
    /// The level this GUI's own input asked for while held (drag, wheel, keys, tray wheel),
    /// shown at once in the asked-for look until the speaker settles (see [`Local::settle`]).
    pub active: Option<u8>,
    /// Last own input or reply: [`SETTLE_AFTER`] counts from here.
    pub active_at: Option<Instant>,
    /// Volume requests from this GUI not answered yet.
    pub in_flight: u32,
    /// The level when the current drag started; the big-jump limit counts from here so a drag
    /// never stalls on a speaker that is still catching up.
    pub drag_start: Option<u8>,
    /// Where the current drag is.
    pub drag_to: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    pub change: VolumeChange,
    pub force: bool,
}

impl Local {
    /// A new snapshot of the shown speaker arrived.
    pub fn on_snapshot(&mut self, s: &SpeakerSnapshot, now: Instant) {
        let p = phase(s);
        if p == Phase::Held
            && let Some(v) = s.volume.as_ref().filter(|v| v.live && !v.pending)
        {
            self.confirmed = Some(v.value);
        }
        let pending = p == Phase::Held && s.volume.as_ref().is_some_and(|v| v.pending);
        self.pending_since = if pending { self.pending_since.or(Some(now)) } else { None };
        if !matches!(p, Phase::Connecting | Phase::Retrying) {
            self.tray_waiting = 0;
        }
        if !matches!(p, Phase::Held) {
            self.big_jump = None;
            self.refused = None;
            self.active = None;
        }
        self.settle(s, now);
        if let Some((to, _)) = self.switching {
            let src = s.source.as_ref();
            if src.is_some_and(|v| v.value == to && v.pending) {
                self.switch_seen = true;
            }
            let done = src.is_some_and(|v| v.value == to && v.live && !v.pending);
            // The agent gave up (it resends once): the speaker settled on another input.
            let failed = self.switch_seen && src.is_some_and(|v| v.value != to && !v.pending);
            if done {
                self.switching = None;
                if to == Source::Bluetooth {
                    self.bluetooth_hint_until = Some(now + BLUETOOTH_HINT_FOR);
                }
            } else if failed {
                self.switching = None;
                self.switch_failed = Some((to, now + SWITCH_FAILED_FOR));
            } else if !matches!(p, Phase::Held | Phase::Connecting | Phase::Retrying) {
                self.switching = None;
            }
        }
    }

    /// The level control was pressed or dragged to `step` (already within the limit). Returns
    /// the level to send now: up to [`BIG_JUMP`] above where the drag started; past that the
    /// steps only show outlined until the drag ends ([`Local::drag_end`]).
    pub fn drag(&mut self, s: &SpeakerSnapshot, step: u8, now: Instant) -> Option<u8> {
        self.refused = None;
        self.big_jump = None;
        let start = *self.drag_start.get_or_insert(self.base(s).clamp(0, 255) as u8);
        self.drag_to = Some(step);
        self.touch(now);
        self.active = Some(step);
        (i32::from(step) <= i32::from(start) + BIG_JUMP).then_some(step)
    }

    /// The drag ended. True if it ended too far up and now asks `Keep` or `Go to`.
    pub fn drag_end(&mut self, now: Instant) -> bool {
        let (Some(start), Some(to)) = (self.drag_start.take(), self.drag_to.take()) else { return false };
        self.touch(now);
        if i32::from(to) > i32::from(start) + BIG_JUMP {
            self.big_jump = Some((to, now));
            self.active = None;
            true
        } else {
            false
        }
    }

    /// A relative change from this GUI (minus, plus, arrow keys, the wheel here or over the
    /// tray icon): the level it should end at, shown at once. Cancels a big jump.
    pub fn nudge_to(&mut self, s: &SpeakerSnapshot, d: i32, now: Instant) -> u8 {
        self.nudge();
        let max = s.volume_max.unwrap_or(31);
        let limit = i32::from(s.volume_limit.unwrap_or(max).min(max));
        let known = s.volume.as_ref().map_or(0, |v| i32::from(v.value));
        let from = self.active.map_or(known, i32::from);
        // Increases stop at the limit; a level already above it is never moved down by one.
        let to = if d > 0 { (from + d).min(limit.max(from)) } else { (from + d).max(0) };
        self.active = Some(to as u8);
        self.touch(now);
        to as u8
    }

    /// How own input shows while held, as (level, target, sure): solid at once for a normal
    /// change (D3 hands-on check: a failure snaps back with a message anyway); outlined above
    /// the drag limit; grey once the speaker is slower than [`SLOW_AFTER`].
    pub fn own(&self, now: Instant) -> Option<(i32, i32, bool)> {
        let a = i32::from(self.active?);
        let confirmed = self.confirmed.map_or(a, i32::from);
        if let Some(start) = self.drag_start {
            let top = i32::from(start) + BIG_JUMP;
            if a > top {
                return Some((top.max(confirmed.min(top)), a, false));
            }
        }
        let slow = self.in_flight > 0 && self.active_at.is_some_and(|t| now.duration_since(t) >= SLOW_AFTER);
        Some(if slow { (confirmed, a, false) } else { (a, a, true) })
    }

    /// Any relative change cancels a big jump and a refused change.
    pub fn nudge(&mut self) {
        self.big_jump = None;
        self.refused = None;
    }

    pub fn touch(&mut self, now: Instant) {
        self.active_at = Some(now);
    }

    /// Lets own input give way to the speaker: once nothing is in flight or pending, the drag
    /// is over, and either the speaker reached the asked level or [`SETTLE_AFTER`] passed
    /// (the agent may have trimmed the change). True if it changed anything.
    pub fn settle(&mut self, s: &SpeakerSnapshot, now: Instant) -> bool {
        let Some(a) = self.active else { return false };
        let pending = s.volume.as_ref().is_some_and(|v| v.pending);
        let reached = self.confirmed == Some(a);
        let quiet = self.active_at.is_none_or(|t| now.duration_since(t) >= SETTLE_AFTER);
        if self.in_flight == 0 && !pending && self.drag_start.is_none() && (reached || quiet) {
            self.active = None;
            true
        } else {
            false
        }
    }

    /// Drops what has timed out. True if anything changed.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.big_jump.is_some_and(|(_, at)| now.duration_since(at) >= BIG_JUMP_FOR) {
            self.big_jump = None;
            changed = true;
        }
        if self.bluetooth_hint_until.is_some_and(|t| now >= t) {
            self.bluetooth_hint_until = None;
            changed = true;
        }
        if self.switch_failed.is_some_and(|(_, t)| now >= t) {
            self.switch_failed = None;
            changed = true;
        }
        changed
    }

    /// A pending change still inside [`PENDING_GRACE`]: show the last confirmed level as it is.
    pub fn in_grace(&self, now: Instant) -> bool {
        self.confirmed.is_some() && self.pending_since.is_some_and(|t| now.duration_since(t) < PENDING_GRACE)
    }

    /// The level a change starts from: confirmed when held, else the last known.
    fn base(&self, s: &SpeakerSnapshot) -> i32 {
        let known = s.volume.as_ref().map_or(0, |v| i32::from(v.value));
        match phase(s) {
            Phase::Held => self.confirmed.map_or(known, i32::from),
            _ => known,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Knob,
    Ring,
    RingDot,
    Broken,
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Steps,
    TryNow,
    Resume,
    GoTo(u8),
    TryAgain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Footer {
    Link,
    Choosing,
    Released,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputText {
    pub source: Source,
    pub label: String,
    pub name: String,
    pub selected: bool,
    pub live: bool,
    /// 2: switching to it, 1: switching away from it.
    pub outline: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelText {
    pub has_speaker: bool,
    pub name: String,
    pub state_word: String,
    pub mark: MarkKind,
    /// The notch's level, out of `max`.
    pub mark_level: u8,
    pub mark_live: bool,
    pub max: u8,
    pub level: i32,
    pub target: i32,
    pub limit: i32,
    /// Fills are confirmed (accent), not last known (grey).
    pub confirmed: bool,
    pub number: i32,
    pub number_sure: bool,
    pub message: String,
    pub action: Action,
    pub enabled: bool,
    pub footer: Footer,
    pub inputs: Vec<InputText>,
}

impl PanelText {
    /// The secondary button next to `Go to` (big jump): stay where it is.
    pub fn keep_label(&self) -> String {
        match self.action {
            Action::GoTo(_) => format!("Keep {}", self.level),
            _ => String::new(),
        }
    }

    pub fn action_label(&self) -> String {
        match self.action {
            Action::Steps => String::new(),
            Action::TryNow => "Try now".into(),
            Action::Resume => "Resume control".into(),
            Action::GoTo(n) => format!("Go to {n}"),
            Action::TryAgain => "Try again".into(),
        }
    }

    /// For a screen reader: `14 of 31`, adding `not confirmed` when that's true.
    pub fn a11y_value(&self) -> String {
        let v = format!("{} of {}", self.number, self.max);
        if self.number_sure { v } else { format!("{v}, not confirmed") }
    }
}

pub fn input_label(s: Source) -> String {
    match s {
        Source::Aux => "AUX".into(),
        Source::Rca => "RCA".into(),
        Source::Bluetooth => "Bluetooth".into(),
        Source::Optical => "Optical".into(),
        Source::Hdmi => "HDMI".into(),
        Source::HdmiEarc => "HDMI eARC".into(),
        Source::UsbC => "USB-C".into(),
        Source::Wifi => "Wi-Fi".into(),
        other => format!("{other:?}"),
    }
}

/// The panel for the shown speaker (`None`: no speaker added yet).
pub fn panel(
    s: Option<&SpeakerSnapshot>,
    prefs: &Preferences,
    local: &Local,
    now: Instant,
    clock: &dyn Fn(u64) -> Option<String>,
) -> PanelText {
    let Some(s) = s else {
        return PanelText {
            has_speaker: false,
            name: "Detent".into(),
            state_word: String::new(),
            mark: MarkKind::Empty,
            mark_level: 0,
            mark_live: false,
            max: 31,
            level: 0,
            target: 0,
            limit: 31,
            confirmed: false,
            number: 0,
            number_sure: false,
            message: "No speaker yet. Add one in Settings.".into(),
            action: Action::Steps,
            enabled: false,
            footer: Footer::None,
            inputs: Vec::new(),
        };
    };
    let p = phase(s);
    let max = s.volume_max.unwrap_or(31);
    let limit = i32::from(s.volume_limit.unwrap_or(max).min(max));
    let cap = i32::from(prefs.volume_cap);
    let known = s.volume.as_ref().map_or(0, |v| i32::from(v.value));
    let pending = s.volume.as_ref().is_some_and(|v| v.pending);

    let mut t = PanelText {
        has_speaker: true,
        name: s.name.clone(),
        state_word: String::new(),
        mark: MarkKind::Ring,
        mark_level: known as u8,
        mark_live: false,
        max,
        level: known,
        target: known,
        limit,
        confirmed: false,
        number: known,
        number_sure: false,
        message: String::new(),
        action: Action::Steps,
        enabled: true,
        footer: if local.choosing_release { Footer::Choosing } else { Footer::Link },
        inputs: inputs(s, prefs, local, p),
    };
    let of = if limit < i32::from(max) { format!("of {max}, limit {limit}") } else { format!("of {max}") };

    match p {
        Phase::Held => {
            let grace = pending && local.in_grace(now);
            let level = if pending { local.confirmed.map_or(known, i32::from) } else { known };
            let (level, shown, sure) = match local.own(now) {
                Some(own) => own,
                None if grace => (level, level, true),
                None => (level, known, !pending),
            };
            t.level = level;
            t.target = shown;
            t.number = shown;
            t.number_sure = sure;
            t.confirmed = true;
            t.mark = MarkKind::Knob;
            t.mark_level = level as u8;
            t.mark_live = true;
            t.message = of;
            if let Some((ask, _)) = local.big_jump {
                let ask = i32::from(ask);
                t.target = ask;
                t.number = ask;
                t.number_sure = false;
                t.message =
                    format!("That's {} louder in one go. Still at {level} until you confirm.", ask - level);
                t.action = Action::GoTo(ask as u8);
            } else if local.refused.is_some() {
                t.message = format!("The speaker didn't take that change. It's still at {level}.");
                t.action = Action::TryAgain;
            } else if let Some((to, _)) = local.switching {
                t.message = format!("Switching to {}.", input_label(to));
            } else if let Some((to, _)) = local.switch_failed.filter(|(_, until)| now < *until) {
                t.message = format!("The speaker didn't switch to {}. Try again.", input_label(to));
            } else if local.bluetooth_hint_until.is_some_and(|u| now < u)
                && s.source.as_ref().is_some_and(|v| v.value == Source::Bluetooth)
            {
                t.message = match prefs.speakers.get(&s.key).and_then(|p| p.inputs.get(&Source::Bluetooth)) {
                    Some(n) if !n.is_empty() => {
                        format!("On Bluetooth. If your {n} stays quiet, press play there.")
                    }
                    _ => "On Bluetooth. If it stays quiet, press play on your device.".into(),
                };
            }
        }
        Phase::Connecting | Phase::Retrying => {
            let mut waiting = local.waiting + local.tray_waiting;
            if let Some(a) = local.asked {
                t.target = i32::from(a);
                t.number = t.target;
                waiting = t.target - known;
            } else if waiting != 0 {
                t.target = (known + waiting).clamp(0, limit.max(known).min(known + cap));
                t.number = t.target;
            }
            t.mark_level = t.target as u8;
            let (word, msg) = match (p, waiting != 0) {
                (Phase::Connecting, false) => ("Connecting", "Connecting. This is the last level it had."),
                (Phase::Connecting, true) => {
                    ("Connecting", "Connecting. Your change goes through once it answers.")
                }
                (_, false) => ("Reconnecting", "Lost it for a moment. Reconnecting by itself."),
                (_, true) => ("Reconnecting", "Reconnecting. Your change goes through once it answers."),
            };
            t.state_word = word.into();
            t.message = msg.into();
        }
        Phase::InUse => {
            t.state_word = "In use elsewhere".into();
            t.message = "Another device has control. Detent takes over once it lets go.".into();
            t.action = Action::TryNow;
            t.enabled = false;
            t.mark = MarkKind::RingDot;
        }
        Phase::NotSeen => {
            t.state_word = "Can't find it".into();
            t.message = "It may be off, out of range or in use. Still looking.".into();
            t.action = Action::TryNow;
            t.enabled = false;
            t.mark = MarkKind::Broken;
        }
        Phase::Released => {
            t.state_word = "Released".into();
            t.message = match s.link.resume_in_secs.and_then(clock) {
                Some(at) => format!("Released until {at}. The Marshall app can connect now."),
                None => "Released until you resume. The Marshall app can connect now.".into(),
            };
            t.action = Action::Resume;
            t.enabled = false;
            t.mark = MarkKind::Empty;
            t.footer = Footer::Released;
        }
    }
    t
}

fn inputs(s: &SpeakerSnapshot, prefs: &Preferences, local: &Local, p: Phase) -> Vec<InputText> {
    let names = prefs.speakers.get(&s.key).map(|p| &p.inputs);
    let mut order: Vec<Source> = INPUT_ORDER.iter().copied().filter(|x| s.sources.contains(x)).collect();
    order.extend(s.sources.iter().copied().filter(|x| !INPUT_ORDER.contains(x)));
    let current = s.source.as_ref();
    order
        .into_iter()
        .map(|src| {
            let outline = match local.switching {
                Some((to, _)) if to == src => 2,
                Some((_, Some(from))) if from == src => 1,
                _ => 0,
            };
            InputText {
                source: src,
                label: input_label(src),
                name: names.and_then(|n| n.get(&src)).cloned().unwrap_or_default(),
                selected: outline == 0
                    && local.switching.is_none()
                    && current.is_some_and(|v| v.value == src),
                live: p == Phase::Held && current.is_some_and(|v| v.live && !v.pending),
                outline,
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadoutText {
    pub name: String,
    /// Top of the volume range.
    pub max: u8,
    pub number: i32,
    pub number_sure: bool,
    pub level: i32,
    pub target: i32,
    pub confirmed: bool,
    pub message: String,
}

/// The readout while the wheel turns over the tray icon (spec §8).
pub fn readout(s: &SpeakerSnapshot, prefs: &Preferences, local: &Local, now: Instant) -> ReadoutText {
    let p = phase(s);
    let max = s.volume_max.unwrap_or(31);
    let limit = i32::from(s.volume_limit.unwrap_or(max).min(max));
    let known = s.volume.as_ref().map_or(0, |v| i32::from(v.value));
    let pending = s.volume.as_ref().is_some_and(|v| v.pending);
    let mut r = ReadoutText {
        name: s.name.clone(),
        max,
        number: known,
        number_sure: false,
        level: known,
        target: known,
        confirmed: false,
        message: String::new(),
    };
    match p {
        Phase::Held => {
            r.level = if pending || local.active.is_some() {
                local.confirmed.map_or(known, i32::from)
            } else {
                known
            };
            if let Some((level, target, sure)) = local.own(now) {
                r.level = level;
                r.target = target;
                r.number = target;
                r.number_sure = sure;
            } else {
                if pending && local.in_grace(now) {
                    r.target = r.level;
                    r.number = r.level;
                }
                r.number_sure = !pending || local.in_grace(now);
            }
            r.confirmed = true;
        }
        Phase::Connecting | Phase::Retrying => {
            let w = local.tray_waiting;
            if w != 0 {
                r.target = (known + w).clamp(0, limit.max(known).min(known + i32::from(prefs.volume_cap)));
                r.number = r.target;
            }
            r.message = match (p, w != 0) {
                (Phase::Connecting, true) => "Connecting. Your change is waiting.",
                (Phase::Connecting, false) => "Connecting. This is the last level it had.",
                _ => "Reconnecting by itself.",
            }
            .into();
        }
        Phase::InUse => r.message = "Another device has control.".into(),
        Phase::NotSeen => r.message = "Can't find it right now.".into(),
        Phase::Released => r.message = "Released. Open the panel to resume.".into(),
    }
    r
}

/// The notch of the tray mark as an SVG path on a 16-unit box (spec §6): a rounded rectangle
/// 2.3 by 6.2 at x 6.85, y 1.5, rotated about 8,8 by `-135 + level / max * 270` degrees.
pub fn notch(level: u8, max: u8) -> String {
    let max = f64::from(max.max(1));
    let a = (-135.0 + f64::from(level.min(max as u8)) / max * 270.0).to_radians();
    let (sin, cos) = a.sin_cos();
    let rot =
        |x: f64, y: f64| (8.0 + (x - 8.0) * cos - (y - 8.0) * sin, 8.0 + (x - 8.0) * sin + (y - 8.0) * cos);
    let r = 1.15;
    // Centre line from y 2.65 to y 6.55 at x 8, with half-circle ends.
    let (a1, b1) = (rot(8.0 + r, 2.65), rot(8.0 + r, 6.55));
    let (b2, a2) = (rot(8.0 - r, 6.55), rot(8.0 - r, 2.65));
    format!(
        "M {:.3} {:.3} L {:.3} {:.3} A {r} {r} 0 0 1 {:.3} {:.3} L {:.3} {:.3} A {r} {r} 0 0 1 {:.3} {:.3} Z",
        a1.0, a1.1, b1.0, b1.1, b2.0, b2.1, a2.0, a2.1, a1.0, a1.1
    )
}

/// A Woburn III on AUX, for tests and `--preview`.
pub fn sample(state: LinkState, reason: Option<WaitReason>, volume: u8) -> SpeakerSnapshot {
    use md_protocol::{Link, Origin, SpeakerKey, Value};
    let live = state == LinkState::Held;
    SpeakerSnapshot {
        key: SpeakerKey::new("woburn-iii").expect("valid key"),
        name: "Woburn III".into(),
        model: None,
        firmware: None,
        link: Link { state, reason, since_ms: 0, resume_in_secs: None },
        volume: Some(Value { value: volume, origin: Origin::Read, age_ms: 0, pending: false, live }),
        volume_max: Some(31),
        volume_limit: None,
        source: Some(Value { value: Source::Aux, origin: Origin::Read, age_ms: 0, pending: false, live }),
        sources: vec![Source::Bluetooth, Source::Aux, Source::Rca, Source::Hdmi],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sample as speaker;

    fn show(s: &SpeakerSnapshot, local: &Local) -> PanelText {
        panel(Some(s), &Preferences::default(), local, Instant::now(), &|_| Some("10:12 pm".into()))
    }

    fn held_local(s: &SpeakerSnapshot) -> Local {
        let mut l = Local::default();
        l.on_snapshot(s, Instant::now());
        l
    }

    #[test]
    fn held_is_confirmed_and_inputs_follow_the_design_order() {
        let s = speaker(LinkState::Held, None, 14);
        let t = show(&s, &held_local(&s));
        assert_eq!((t.level, t.target, t.number, t.number_sure, t.confirmed), (14, 14, 14, true, true));
        assert_eq!((t.message.as_str(), t.state_word.as_str(), t.action), ("of 31", "", Action::Steps));
        assert_eq!(t.mark, MarkKind::Knob);
        let labels: Vec<_> = t.inputs.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["AUX", "RCA", "HDMI", "Bluetooth"]);
        assert!(t.inputs[0].selected && t.inputs[0].live);
        assert_eq!(t.a11y_value(), "14 of 31");
    }

    #[test]
    fn limit_shows_in_the_message() {
        let mut s = speaker(LinkState::Held, None, 18);
        s.volume_limit = Some(24);
        let t = show(&s, &held_local(&s));
        assert_eq!((t.message.as_str(), t.limit), ("of 31, limit 24", 24));
    }

    #[test]
    fn a_pending_change_is_outlined_and_grey_until_confirmed() {
        let s = speaker(LinkState::Held, None, 14);
        let local = held_local(&s);
        let mut local = local;
        let mut p = s.clone();
        p.volume.as_mut().unwrap().pending = true;
        p.volume.as_mut().unwrap().value = 16;
        let t0 = Instant::now();
        local.on_snapshot(&p, t0);
        // A quick confirmation never shows the asked-for look: still 14, confirmed.
        let quick = panel(Some(&p), &Preferences::default(), &local, t0, &|_| None);
        assert_eq!((quick.level, quick.target, quick.number, quick.number_sure), (14, 14, 14, true));
        let r = readout(&p, &Preferences::default(), &local, t0);
        assert_eq!((r.number, r.target, r.number_sure), (14, 14, true));
        // A slow one does: outlined to 16, grey number.
        let slow = t0 + PENDING_GRACE;
        let t = panel(Some(&p), &Preferences::default(), &local, slow, &|_| None);
        assert_eq!((t.level, t.target, t.number, t.number_sure), (14, 16, 16, false));
        assert_eq!(t.a11y_value(), "16 of 31, not confirmed");
        // Confirmed: the grace ends.
        local.on_snapshot(&speaker(LinkState::Held, None, 16), slow);
        assert!(local.pending_since.is_none() && local.confirmed == Some(16));
    }

    #[test]
    fn a_drag_sends_up_to_six_live_and_asks_only_after_letting_go() {
        let s = speaker(LinkState::Held, None, 14);
        let mut local = held_local(&s);
        let t0 = Instant::now();
        // Up to start + 6 goes out live, even while the speaker still lags behind.
        assert_eq!(local.drag(&s, 18, t0), Some(18));
        assert_eq!(local.drag(&s, 20, t0), Some(20));
        // Past that: shown, not sent, and no prompt while dragging.
        assert_eq!(local.drag(&s, 25, t0), None);
        // Solid up to start + 6, outlined above it, grey number.
        let t = show(&s, &local);
        assert_eq!(
            (t.level, t.target, t.number, t.number_sure, t.action),
            (20, 25, 25, false, Action::Steps)
        );
        // Letting go up there asks, with a way back.
        assert!(local.drag_end(t0));
        let t = show(&s, &local);
        assert_eq!(t.message, "That's 11 louder in one go. Still at 14 until you confirm.");
        assert_eq!(
            (t.action, t.action_label(), t.keep_label()),
            (Action::GoTo(25), "Go to 25".into(), "Keep 14".into())
        );
        assert_eq!((t.level, t.target, t.number_sure, t.mark_level), (14, 25, false, 14));
        // The wheel or a new drag cancels it; so do 8 seconds.
        local.nudge_to(&s, -1, t0);
        assert!(local.big_jump.is_none());
        local.drag(&s, 25, t0);
        local.drag_end(t0);
        assert!(!local.expire(t0 + Duration::from_secs(7)));
        assert!(local.expire(t0 + BIG_JUMP_FOR));
        assert!(local.big_jump.is_none());
    }

    #[test]
    fn a_drag_back_within_six_never_asks_and_going_down_never_does() {
        let s = speaker(LinkState::Held, None, 30);
        let mut local = held_local(&s);
        let t0 = Instant::now();
        assert_eq!(local.drag(&s, 0, t0), Some(0));
        assert!(!local.drag_end(t0));
        let s = speaker(LinkState::Held, None, 14);
        let mut local = held_local(&s);
        local.drag(&s, 26, t0);
        assert_eq!(local.drag(&s, 19, t0), Some(19));
        assert!(!local.drag_end(t0));
    }

    #[test]
    fn own_input_shows_at_once_then_gives_way_to_the_speaker() {
        let s = speaker(LinkState::Held, None, 8);
        let mut local = held_local(&s);
        let t0 = Instant::now();
        for _ in 0..3 {
            local.nudge_to(&s, 1, t0);
        }
        local.in_flight = 3;
        // Solid at once: a normal change doesn't wait for the speaker to look right.
        let t = panel(Some(&s), &Preferences::default(), &local, t0, &|_| None);
        assert_eq!((t.level, t.target, t.number, t.number_sure), (11, 11, 11, true));
        let r = readout(&s, &Preferences::default(), &local, t0);
        assert_eq!((r.level, r.number, r.number_sure), (11, 11, true));
        // A speaker slower than a second turns it grey, outlined from what it confirmed.
        let t = panel(Some(&s), &Preferences::default(), &local, t0 + SLOW_AFTER, &|_| None);
        assert_eq!((t.level, t.target, t.number_sure), (8, 11, false));
        // Halfway there: still showing where it's going, not flashing back to 9.
        local.in_flight = 0;
        local.on_snapshot(&speaker(LinkState::Held, None, 9), t0);
        assert_eq!(show(&speaker(LinkState::Held, None, 9), &local).number, 11);
        // Reached: confirmed look.
        let done = speaker(LinkState::Held, None, 11);
        local.on_snapshot(&done, t0);
        assert!(local.active.is_none());
        let t = show(&done, &local);
        assert_eq!((t.level, t.number, t.number_sure), (11, 11, true));
        // Trimmed by the agent (never reached): gives way after a second of quiet.
        local.nudge_to(&done, 5, t0);
        assert!(!local.settle(&done, t0 + Duration::from_millis(900)));
        assert!(local.settle(&done, t0 + SETTLE_AFTER));
    }

    #[test]
    fn increases_stop_at_the_limit() {
        let mut s = speaker(LinkState::Held, None, 22);
        s.volume_limit = Some(24);
        let mut local = held_local(&s);
        let t0 = Instant::now();
        assert_eq!(local.nudge_to(&s, 5, t0), 24);
        assert_eq!(local.nudge_to(&s, -30, t0), 0);
    }

    #[test]
    fn connecting_shows_the_last_level_in_grey_with_the_change_waiting() {
        let s = speaker(LinkState::Connecting, None, 14);
        let mut local = Local::default();
        let t = show(&s, &local);
        assert_eq!((t.state_word.as_str(), t.confirmed, t.number_sure), ("Connecting", false, false));
        assert_eq!(t.message, "Connecting. This is the last level it had.");
        assert_eq!(t.mark, MarkKind::Ring);
        local.waiting = -4;
        let t = show(&s, &local);
        assert_eq!((t.level, t.target, t.number, t.mark_level), (14, 10, 10, 10));
        assert_eq!(t.message, "Connecting. Your change goes through once it answers.");
        // Up stops at +6, like the agent's clamp.
        local.waiting = 20;
        assert_eq!(show(&s, &local).target, 20);
    }

    #[test]
    fn retrying_in_use_not_seen_and_released() {
        let s = speaker(LinkState::Waiting, Some(WaitReason::Retrying), 14);
        let t = show(&s, &Local::default());
        assert_eq!((t.state_word.as_str(), t.action), ("Reconnecting", Action::Steps));
        assert_eq!(t.message, "Lost it for a moment. Reconnecting by itself.");

        let s = speaker(LinkState::Waiting, Some(WaitReason::InUse), 14);
        let t = show(&s, &Local::default());
        assert_eq!((t.state_word.as_str(), t.action, t.enabled), ("In use elsewhere", Action::TryNow, false));
        assert_eq!(t.message, "Another device has control. Detent takes over once it lets go.");
        assert_eq!(t.mark, MarkKind::RingDot);

        let s = speaker(LinkState::Waiting, Some(WaitReason::NotSeen), 14);
        let t = show(&s, &Local::default());
        assert_eq!((t.state_word.as_str(), t.mark), ("Can't find it", MarkKind::Broken));
        assert_eq!(t.message, "It may be off, out of range or in use. Still looking.");

        let mut s = speaker(LinkState::Released, None, 14);
        let t = show(&s, &Local::default());
        assert_eq!(t.message, "Released until you resume. The Marshall app can connect now.");
        assert_eq!(
            (t.action_label().as_str(), t.footer, t.enabled),
            ("Resume control", Footer::Released, false)
        );
        s.link.resume_in_secs = Some(600);
        assert_eq!(
            show(&s, &Local::default()).message,
            "Released until 10:12 pm. The Marshall app can connect now."
        );
    }

    #[test]
    fn a_refused_change_says_where_it_still_is() {
        let s = speaker(LinkState::Held, None, 14);
        let mut local = held_local(&s);
        local.refused = Some(Retry { change: VolumeChange::Set(16), force: false });
        let t = show(&s, &local);
        assert_eq!(t.message, "The speaker didn't take that change. It's still at 14.");
        assert_eq!(t.action, Action::TryAgain);
    }

    #[test]
    fn switching_outlines_both_inputs_then_hints_on_bluetooth() {
        let s = speaker(LinkState::Held, None, 14);
        let mut local = held_local(&s);
        local.switching = Some((Source::Bluetooth, Some(Source::Aux)));
        let t = show(&s, &local);
        assert_eq!(t.message, "Switching to Bluetooth.");
        let outlines: Vec<_> = t.inputs.iter().map(|i| (i.outline, i.selected)).collect();
        assert_eq!(outlines, [(1, false), (0, false), (0, false), (2, false)]);

        let mut done = s.clone();
        done.source.as_mut().unwrap().value = Source::Bluetooth;
        let now = Instant::now();
        local.on_snapshot(&done, now);
        assert!(local.switching.is_none());
        let mut prefs = Preferences::default();
        let key = done.key.clone();
        prefs.speakers.entry(key).or_default().inputs.insert(Source::Bluetooth, "iPad".into());
        let t = panel(Some(&done), &prefs, &local, now, &|_| None);
        assert_eq!(t.message, "On Bluetooth. If your iPad stays quiet, press play there.");
        assert_eq!(t.inputs[3].name, "iPad");
        let later = now + BLUETOOTH_HINT_FOR;
        assert!(local.expire(later));
        assert_eq!(panel(Some(&done), &prefs, &local, later, &|_| None).message, "of 31");
    }

    #[test]
    fn a_switch_the_speaker_never_makes_ends_with_a_message() {
        let s = speaker(LinkState::Held, None, 14);
        let mut local = held_local(&s);
        let now = Instant::now();
        local.switching = Some((Source::Rca, Some(Source::Aux)));
        // Before the agent shows the switch, the old input settled is no failure.
        local.on_snapshot(&s, now);
        assert!(local.switching.is_some());
        let mut pending = s.clone();
        let src = pending.source.as_mut().unwrap();
        src.value = Source::Rca;
        src.pending = true;
        local.on_snapshot(&pending, now);
        assert_eq!(show(&pending, &local).message, "Switching to RCA.");
        // The agent gave up: the speaker stayed on AUX.
        local.on_snapshot(&s, now);
        assert!(local.switching.is_none());
        assert_eq!(show(&s, &local).message, "The speaker didn't switch to RCA. Try again.");
        assert!(local.expire(now + SWITCH_FAILED_FOR));
        assert_eq!(show(&s, &local).message, "of 31");
    }

    #[test]
    fn readout_messages() {
        let prefs = Preferences::default();
        let s = speaker(LinkState::Held, None, 11);
        let r = readout(&s, &prefs, &held_local(&s), Instant::now());
        assert_eq!((r.number, r.number_sure, r.confirmed, r.message.as_str()), (11, true, true, ""));
        let s = speaker(LinkState::Connecting, None, 14);
        let local = Local { tray_waiting: -4, ..Local::default() };
        let r = readout(&s, &prefs, &local, Instant::now());
        assert_eq!((r.level, r.target, r.message.as_str()), (14, 10, "Connecting. Your change is waiting."));
        let s = speaker(LinkState::Waiting, Some(WaitReason::NotSeen), 14);
        assert_eq!(
            readout(&s, &prefs, &Local::default(), Instant::now()).message,
            "Can't find it right now."
        );
    }

    #[test]
    fn notch_points_up_at_the_middle() {
        // Level 15.5 of 31 is straight up; at 0 it points down-left.
        let mid = notch(31, 62);
        assert!(mid.starts_with("M 9.150 2.650"), "{mid}");
        assert!(notch(0, 31).starts_with("M 4.") || notch(0, 31).starts_with("M 3."), "{}", notch(0, 31));
    }

    #[test]
    fn no_speaker() {
        let t = panel(None, &Preferences::default(), &Local::default(), Instant::now(), &|_| None);
        assert!(!t.has_speaker);
        assert_eq!(t.footer, Footer::None);
    }
}
