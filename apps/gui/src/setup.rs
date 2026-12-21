//! First-time setup (spec §10): pick a paired speaker, connect, hear it change, keep the knob
//! in reach. Or pair a new one first (LE control identity only). Pure: the GUI sends what these methods ask for and feeds back what happened.

use crate::view::{Phase, phase};
use md_protocol::{PairedSpeaker, SpeakerKey, SpeakerSnapshot};
use std::time::{Duration, Instant};

/// Connecting gives up after this long (5 to 16 s is usual; a speaker just switched on took
/// 46 s once).
pub const CONNECT_FOR: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Step {
    #[default]
    Pick,
    /// Looking for a speaker in pairing mode, then pairing it (a `pair` request is out).
    Pair,
    Connecting,
    Test,
    Reach,
}

#[derive(Debug, Clone, Default)]
pub struct Setup {
    pub step: Step,
    /// Supported speakers paired with Windows and not added yet.
    pub paired: Vec<PairedSpeaker>,
    pub selected: usize,
    /// A `paired` request is out.
    pub looking: bool,
    /// Why it came back to step 1, if it did.
    pub message: String,
    /// The speaker being set up, once `add` answered.
    pub key: Option<SpeakerKey>,
    pub name: String,
    since: Option<Instant>,
}

/// Something the GUI has to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Send {
    Nothing,
    /// `add` this device.
    Add(String),
    /// `forget` this speaker (it never unpairs it from Windows).
    Forget(SpeakerKey),
    /// `pair` a speaker in pairing mode.
    Pair,
    /// `pair_cancel`: stop looking.
    PairCancel,
}

impl Setup {
    /// A fresh start at step 1 (the window opened).
    pub fn restart(&mut self) {
        *self = Setup { looking: true, ..Setup::default() };
    }

    pub fn on_paired(&mut self, list: Vec<PairedSpeaker>) {
        self.looking = false;
        let before = self.paired.get(self.selected).map(|p| p.device.clone());
        self.paired = list.into_iter().filter(|p| p.supported).collect();
        self.selected = before.and_then(|d| self.paired.iter().position(|p| p.device == d)).unwrap_or(0);
    }

    pub fn select(&mut self, i: usize) {
        if i < self.paired.len() {
            self.selected = i;
        }
    }

    pub fn connect(&mut self, now: Instant) -> Send {
        let Some(p) = self.paired.get(self.selected).cloned() else { return Send::Nothing };
        if self.step != Step::Pick {
            return Send::Nothing;
        }
        self.step = Step::Connecting;
        self.message.clear();
        self.name = p.name;
        self.key = None;
        self.since = Some(now);
        Send::Add(p.device)
    }

    /// "Pair a new speaker" on step 1.
    pub fn start_pair(&mut self) -> Send {
        if self.step != Step::Pick {
            return Send::Nothing;
        }
        self.step = Step::Pair;
        self.message.clear();
        Send::Pair
    }

    /// `pair` answered: connect to it straight away, as if picked.
    pub fn paired_new(&mut self, p: PairedSpeaker, now: Instant) -> Send {
        if self.step != Step::Pair {
            // Cancelled meanwhile; it stays paired with Windows and shows up in the list.
            return Send::Nothing;
        }
        self.step = Step::Connecting;
        self.name = p.name;
        self.key = None;
        self.since = Some(now);
        Send::Add(p.device)
    }

    /// `pair` failed (nothing found, Windows refused, or cancelled).
    pub fn pair_failed(&mut self, message: String) {
        if self.step == Step::Pair {
            self.back(message);
        }
    }

    /// `add` answered with the new speaker; `current` is its latest snapshot, if one came.
    pub fn added(&mut self, s: &SpeakerSnapshot, now: Instant) -> Send {
        if self.step != Step::Connecting {
            // Cancelled meanwhile: take it back out.
            return Send::Forget(s.key.clone());
        }
        self.key = Some(s.key.clone());
        self.name = s.name.clone();
        self.on_snapshot(s, now)
    }

    pub fn add_failed(&mut self) {
        if self.step == Step::Connecting {
            self.back(format!("{} can't be added right now. Look again, then connect.", self.name));
        }
    }

    /// A snapshot of any speaker arrived.
    pub fn on_snapshot(&mut self, s: &SpeakerSnapshot, _now: Instant) -> Send {
        if self.step != Step::Connecting || self.key.as_ref() != Some(&s.key) {
            return Send::Nothing;
        }
        let failed = match phase(s) {
            Phase::Held => {
                self.step = Step::Test;
                return Send::Nothing;
            }
            Phase::InUse => format!(
                "Another device has control of {}. Close the Marshall app on your phone or tablet, then connect again.",
                self.name
            ),
            Phase::NotSeen => {
                format!("Can't find {}. Check that it's on and nearby, then connect again.", self.name)
            }
            Phase::Connecting | Phase::Retrying | Phase::Released => return Send::Nothing,
        };
        self.forget_and_back(failed)
    }

    /// Call about once a second while connecting.
    pub fn tick(&mut self, now: Instant) -> Send {
        let late = self.since.is_some_and(|t| now.duration_since(t) >= CONNECT_FOR);
        if self.step != Step::Connecting || !late {
            return Send::Nothing;
        }
        let msg =
            format!("Couldn't connect to {}. Check that it's on and nearby, then connect again.", self.name);
        match self.key {
            Some(_) => self.forget_and_back(msg),
            // `add` never answered: nothing to take back.
            None => {
                self.back(msg);
                Send::Nothing
            }
        }
    }

    pub fn cancel(&mut self) -> Send {
        match self.step {
            Step::Connecting => self.forget_and_back(String::new()),
            Step::Pair => {
                self.back(String::new());
                Send::PairCancel
            }
            _ => Send::Nothing,
        }
    }

    pub fn nothing_changed(&mut self) -> Send {
        match self.step {
            Step::Test => self.forget_and_back("Check that this is the speaker you can hear.".into()),
            _ => Send::Nothing,
        }
    }

    pub fn heard_it(&mut self) {
        if self.step == Step::Test {
            self.step = Step::Reach;
        }
    }

    fn forget_and_back(&mut self, message: String) -> Send {
        let key = self.key.take();
        self.back(message);
        key.map(Send::Forget).unwrap_or(Send::Nothing)
    }

    fn back(&mut self, message: String) {
        self.step = Step::Pick;
        self.message = message;
        self.key = None;
        self.since = None;
        // The forgotten speaker is listed again once `paired` answers.
        self.looking = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::sample;
    use md_protocol::{LinkState, WaitReason};

    fn paired(name: &str, supported: bool) -> PairedSpeaker {
        PairedSpeaker { device: format!("dev-{name}"), name: name.into(), supported }
    }

    fn snapshot(state: LinkState, reason: Option<WaitReason>) -> SpeakerSnapshot {
        let mut s = sample(state, reason, 8);
        s.name = "Woburn III".into();
        s
    }

    fn picked() -> Setup {
        let mut s = Setup::default();
        s.restart();
        s.on_paired(vec![paired("Headphones", false), paired("Woburn III", true)]);
        s
    }

    #[test]
    fn lists_supported_only_and_keeps_the_selection() {
        let mut s = picked();
        assert!(!s.looking);
        assert_eq!(s.paired.len(), 1);
        s.on_paired(vec![paired("Acton III", true), paired("Woburn III", true)]);
        assert_eq!(s.paired[s.selected].name, "Woburn III");
        s.on_paired(vec![]);
        assert_eq!(s.connect(Instant::now()), Send::Nothing, "nothing to connect");
    }

    #[test]
    fn connects_then_tests_then_reach() {
        let now = Instant::now();
        let mut s = picked();
        assert_eq!(s.connect(now), Send::Add("dev-Woburn III".into()));
        assert_eq!(s.step, Step::Connecting);
        let connecting = snapshot(LinkState::Connecting, None);
        assert_eq!(s.added(&connecting, now), Send::Nothing);
        assert_eq!(s.step, Step::Connecting);
        assert_eq!(s.on_snapshot(&snapshot(LinkState::Held, None), now), Send::Nothing);
        assert_eq!(s.step, Step::Test);
        s.heard_it();
        assert_eq!(s.step, Step::Reach);
    }

    #[test]
    fn held_before_the_add_reply() {
        let now = Instant::now();
        let mut s = picked();
        s.connect(now);
        let held = snapshot(LinkState::Held, None);
        assert_eq!(s.on_snapshot(&held, now), Send::Nothing, "key not known yet");
        assert_eq!(s.added(&held, now), Send::Nothing);
        assert_eq!(s.step, Step::Test);
    }

    #[test]
    fn failures_forget_and_go_back_with_a_message() {
        let now = Instant::now();
        let held = snapshot(LinkState::Held, None);
        for (reason, starts) in [(WaitReason::InUse, "Another device"), (WaitReason::NotSeen, "Can't find")] {
            let mut s = picked();
            s.connect(now);
            s.added(&snapshot(LinkState::Connecting, None), now);
            let out = s.on_snapshot(&snapshot(LinkState::Waiting, Some(reason)), now);
            assert_eq!(out, Send::Forget(held.key.clone()));
            assert_eq!(s.step, Step::Pick);
            assert!(s.message.starts_with(starts), "{}", s.message);
            assert!(s.looking, "looks again for the list");
        }

        let mut s = picked();
        s.connect(now);
        s.added(&snapshot(LinkState::Connecting, None), now);
        assert_eq!(s.tick(now + Duration::from_secs(5)), Send::Nothing);
        assert_eq!(s.tick(now + CONNECT_FOR), Send::Forget(held.key.clone()));
        assert!(s.message.starts_with("Couldn't connect"));

        let mut s = picked();
        s.connect(now);
        assert_eq!(s.tick(now + CONNECT_FOR), Send::Nothing, "add never answered");
        assert_eq!(s.step, Step::Pick);

        let mut s = picked();
        s.connect(now);
        s.add_failed();
        assert_eq!(s.step, Step::Pick);
        assert!(s.message.contains("can't be added"));
    }

    #[test]
    fn cancel_and_nothing_changed() {
        let now = Instant::now();
        let held = snapshot(LinkState::Held, None);
        let mut s = picked();
        s.connect(now);
        assert_eq!(s.cancel(), Send::Nothing, "add not answered yet");
        assert_eq!(s.added(&held, now), Send::Forget(held.key.clone()), "late reply is taken back");

        let mut s = picked();
        s.connect(now);
        s.added(&snapshot(LinkState::Connecting, None), now);
        assert_eq!(s.cancel(), Send::Forget(held.key.clone()));
        assert_eq!((s.step, s.message.as_str()), (Step::Pick, ""));

        let mut s = picked();
        s.connect(now);
        s.added(&held, now);
        assert_eq!(s.nothing_changed(), Send::Forget(held.key.clone()));
        assert_eq!(s.message, "Check that this is the speaker you can hear.");
    }

    #[test]
    fn pairs_a_new_speaker_then_connects() {
        let now = Instant::now();
        let mut s = picked();
        assert_eq!(s.start_pair(), Send::Pair);
        assert_eq!(s.step, Step::Pair);
        assert_eq!(s.start_pair(), Send::Nothing, "already pairing");
        assert_eq!(s.paired_new(paired("Woburn III", true), now), Send::Add("dev-Woburn III".into()));
        assert_eq!((s.step, s.name.as_str()), (Step::Connecting, "Woburn III"));
        assert_eq!(s.on_snapshot(&snapshot(LinkState::Held, None), now), Send::Nothing, "key not known yet");
        assert_eq!(s.tick(now + CONNECT_FOR), Send::Nothing);
        assert_eq!(s.step, Step::Pick, "gives up like a picked speaker");
    }

    #[test]
    fn pairing_can_be_cancelled_or_fail() {
        let now = Instant::now();
        let mut s = picked();
        s.start_pair();
        assert_eq!(s.cancel(), Send::PairCancel);
        assert_eq!((s.step, s.message.as_str()), (Step::Pick, ""));
        assert_eq!(s.paired_new(paired("Woburn III", true), now), Send::Nothing, "late answer ignored");
        assert_eq!(s.step, Step::Pick);
        s.pair_failed("late".into());
        assert_eq!(s.message, "", "late failure ignored");

        s.start_pair();
        s.pair_failed("No speaker in pairing mode was found.".into());
        assert_eq!((s.step, s.message.as_str()), (Step::Pick, "No speaker in pairing mode was found."));
        assert!(s.looking, "the list is refreshed");
    }
}
