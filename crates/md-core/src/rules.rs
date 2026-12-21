//! Pure decision rules (ADRs 0006, 0008). No I/O, no clock: callers pass `now`.

use md_protocol::{ErrorBody, Origin, ReasonCode, VolumeChange};
use tokio::time::{Duration, Instant};

/// How long a command may wait for a link (covers a 3.5–7 s cold connect).
pub const COMMAND_DEADLINE: Duration = Duration::from_secs(8);
/// A stored volume is fresh for relative changes this long after it was observed.
pub const FRESH_FOR: Duration = Duration::from_secs(2);
/// A write the speaker acknowledged counts as its state for this long (ADR 0008 amendment,
/// 2026-12-19): rapid wheel clicks skip the read before each one. A knob turn inside this
/// window is missed by the next relative change; after it, the read catches it as before.
pub const OWN_WRITE_FRESH_FOR: Duration = Duration::from_secs(1);
/// Default maximum increase per command (of 31 on Woburn III).
pub const DEFAULT_VOLUME_CAP: u8 = md_protocol::DEFAULT_VOLUME_CAP;
/// Silent setup retries after a link comes up (drop right after connect).
pub const SETUP_RETRIES: u32 = 3;
/// A source write is confirmed by its notification; read back if none arrives in time.
pub const SOURCE_CONFIRM: Duration = Duration::from_secs(2);
/// Source writes per switch: the first may only wake a speaker in standby (Woburn III,
/// 2026-12-21), the second switches it.
pub const SOURCE_WRITES: u8 = 2;
/// Presence scan window. Woburn III at ~−95 dBm (M5 hardware session): a free slot's control
/// advert arrives every ~1–2 s with losses, first seen 0.5–6.7 s into a scan; a 3 s window
/// missed it in 2 of 6 free scans. Held slots showed no control packet in 110 s.
pub const PRESENCE_SCAN: Duration = Duration::from_secs(15);
/// `in_use` needs a full window without any control packet ...
pub const IN_USE_MIN_LISTEN: Duration = PRESENCE_SCAN;
/// ... while the companion advert proves we can hear the speaker (24–65 per 10 s observed).
pub const IN_USE_MIN_COMPANION: u32 = 10;
/// A presence diagnosis is reused this long before scanning again.
pub const PRESENCE_FRESH: Duration = Duration::from_secs(20);
/// After we close a link the slot stays held for ~4.5 s (Phase 1); an "in use" sighting in this
/// window may be our own link, so it is not reported as another device.
pub const SLOT_SETTLE: Duration = Duration::from_secs(6);
/// Longest timed release accepted.
pub const MAX_RELEASE: Duration = Duration::from_secs(30 * 24 * 3600);

/// What a scan means for a waiting speaker. A diagnosis is shown, never used to reject a
/// command early: commands always wait for their deadline, because the slot can free at any
/// moment (ADR 0014).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// The control identity advertises: the slot is free, a connection should follow.
    Available,
    /// Heard clearly (companion advert) for a full window with the control identity silent:
    /// another device very probably holds the control slot.
    InUse,
    /// Neither advert, or evidence that can't be attributed: off, out of range or in use.
    NotSeen,
    /// No scan possible.
    Unknown,
}

/// Interprets one scan. `settling`: we closed our own link less than [`SLOT_SETTLE`] ago.
pub fn diagnose(sighting: Option<crate::transport::Sighting>, settling: bool) -> Presence {
    match sighting {
        None => Presence::Unknown,
        Some(s) if s.control > 0 => Presence::Available,
        Some(s)
            if s.listened >= IN_USE_MIN_LISTEN
                && s.companion >= IN_USE_MIN_COMPANION
                && !s.ambiguous
                && !settling =>
        {
            Presence::InUse
        }
        Some(_) => Presence::NotSeen,
    }
}

/// A value with where and when it was observed.
#[derive(Debug, Clone, PartialEq)]
pub struct Observed<T> {
    pub value: T,
    pub origin: Origin,
    pub at: Instant,
    /// Target sent, not yet confirmed.
    pub pending: bool,
}

impl<T> Observed<T> {
    pub fn new(value: T, origin: Origin, at: Instant) -> Self {
        Self { value, origin, at, pending: false }
    }

    /// Freshness rule (ADR 0008): a read or a notification within [`FRESH_FOR`], or our own
    /// acknowledged write within [`OWN_WRITE_FRESH_FOR`]. A pending value is never fresh.
    pub fn is_fresh(&self, now: Instant) -> bool {
        let age = now.saturating_duration_since(self.at);
        !self.pending
            && match self.origin {
                Origin::Read | Origin::Notification => age <= FRESH_FOR,
                Origin::OwnWrite => age <= OWN_WRITE_FRESH_FOR,
                Origin::Unknown => false,
            }
    }
}

/// A volume change still waiting to be applied, after merging rapid repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeIntent {
    Set(i32),
    By(i32),
}

impl From<VolumeChange> for VolumeIntent {
    fn from(c: VolumeChange) -> Self {
        match c {
            VolumeChange::Set(v) => VolumeIntent::Set(v.into()),
            VolumeChange::By(d) => VolumeIntent::By(d.into()),
        }
    }
}

/// Merges a later change into a waiting one: `set` replaces, `by` steps add up.
pub fn merge(prev: VolumeIntent, next: VolumeChange) -> VolumeIntent {
    match (prev, VolumeIntent::from(next)) {
        (_, set @ VolumeIntent::Set(_)) => set,
        (VolumeIntent::Set(v), VolumeIntent::By(d)) => VolumeIntent::Set(v + d),
        (VolumeIntent::By(a), VolumeIntent::By(b)) => VolumeIntent::By(a + b),
    }
}

/// Target volume. Absolute values outside the range are invalid; relative steps stop at the ends
/// (a held "volume down" at 0 is not an error).
pub fn resolve(current: u8, intent: VolumeIntent, max: u8) -> Result<u8, ErrorBody> {
    match intent {
        VolumeIntent::Set(v) if (0..=i32::from(max)).contains(&v) => Ok(v as u8),
        VolumeIntent::Set(v) => {
            Err(ErrorBody::new(ReasonCode::Invalid, format!("volume {v} is outside 0..={max}")))
        }
        VolumeIntent::By(d) => Ok((i32::from(current) + d).clamp(0, i32::from(max)) as u8),
    }
}

/// How a volume command meets the increase cap (ADR 0008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapMode {
    /// Above the cap fails with `capped` (CLI default).
    Strict,
    /// Above the cap is trimmed to it (mouse wheel, hotkeys): never fails, never overrides.
    Clamp,
    /// No cap (`force`). The volume limit still applies.
    Force,
}

/// "Never go louder than" (preferences): an increase stops at `limit`. A speaker already above
/// it is never moved down by an increase; decreases are never limited.
pub fn limit(current: u8, target: u8, limit: Option<u8>) -> u8 {
    match limit {
        Some(l) if target > current => target.min(current.max(l)),
        _ => target,
    }
}

/// Applies the increase cap per `mode`; returns the target to write.
pub fn cap(current: u8, target: u8, cap: u8, mode: CapMode) -> Result<u8, ErrorBody> {
    match mode {
        CapMode::Strict => check_cap(current, target, cap, false).map(|()| target),
        CapMode::Clamp => Ok(target.min(current.saturating_add(cap))),
        CapMode::Force => Ok(target),
    }
}

/// Increase cap (ADR 0008): at most `cap` steps up per command over a fresh value, unless
/// forced. Decreases are never limited.
pub fn check_cap(current: u8, target: u8, cap: u8, force: bool) -> Result<(), ErrorBody> {
    let up = target.saturating_sub(current);
    if up > cap && !force {
        return Err(ErrorBody::new(
            ReasonCode::Capped,
            format!("+{up} exceeds the +{cap} cap (from {current} to {target}); add force to override"),
        ));
    }
    Ok(())
}

/// Delay before the next connection attempt after a failure.
pub fn backoff(attempt: u32) -> Duration {
    const STEPS: [u64; 5] = [1, 2, 5, 10, 30];
    Duration::from_secs(STEPS[(attempt as usize).min(STEPS.len() - 1)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnosis_never_guesses() {
        use crate::transport::Sighting;
        let full = PRESENCE_SCAN;
        let s = |control, companion, ambiguous, listened| {
            Some(Sighting { control, companion, ambiguous, listened })
        };
        assert_eq!(diagnose(s(1, 40, false, Duration::from_secs(2)), false), Presence::Available);
        assert_eq!(diagnose(s(1, 0, true, full), true), Presence::Available, "one control packet wins");
        assert_eq!(diagnose(s(0, 40, false, full), false), Presence::InUse, "heard clearly, slot silent");
        // Missed adverts at weak signal: a short window proves nothing (M5: 2 of 6 free scans
        // had no control packet within 3 s).
        assert_eq!(diagnose(s(0, 40, false, Duration::from_secs(3)), false), Presence::NotSeen);
        assert_eq!(diagnose(s(0, 5, false, full), false), Presence::NotSeen, "barely heard");
        assert_eq!(diagnose(s(0, 40, true, full), false), Presence::NotSeen, "can't attribute");
        assert_eq!(diagnose(s(0, 40, false, full), true), Presence::NotSeen, "may be our own link");
        assert_eq!(diagnose(s(0, 0, false, full), false), Presence::NotSeen, "off, away or in use");
        assert_eq!(diagnose(None, false), Presence::Unknown);
    }

    #[test]
    fn freshness() {
        let t0 = Instant::now();
        let v = Observed::new(9u8, Origin::Read, t0);
        assert!(v.is_fresh(t0 + Duration::from_millis(2_000)));
        assert!(!v.is_fresh(t0 + Duration::from_millis(2_001)));
        assert!(Observed::new(9u8, Origin::Notification, t0).is_fresh(t0));
        let ack = Observed::new(9u8, Origin::OwnWrite, t0);
        assert!(ack.is_fresh(t0 + Duration::from_millis(1_000)), "rapid clicks skip the read");
        assert!(!ack.is_fresh(t0 + Duration::from_millis(1_001)), "after a second, read again");
        let pending = Observed { pending: true, ..Observed::new(9u8, Origin::OwnWrite, t0) };
        assert!(!pending.is_fresh(t0));
    }

    #[test]
    fn merging() {
        use VolumeChange::*;
        let i = merge(VolumeIntent::By(1), By(1));
        assert_eq!(merge(i, By(1)), VolumeIntent::By(3));
        assert_eq!(merge(VolumeIntent::By(5), Set(10)), VolumeIntent::Set(10));
        assert_eq!(merge(VolumeIntent::Set(10), By(-2)), VolumeIntent::Set(8));
    }

    #[test]
    fn resolving() {
        assert_eq!(resolve(9, VolumeIntent::By(2), 31), Ok(11));
        assert_eq!(resolve(1, VolumeIntent::By(-4), 31), Ok(0));
        assert_eq!(resolve(30, VolumeIntent::By(4), 31), Ok(31));
        assert_eq!(resolve(9, VolumeIntent::Set(31), 31), Ok(31));
        assert_eq!(resolve(9, VolumeIntent::Set(32), 31).unwrap_err().code, ReasonCode::Invalid);
        assert_eq!(resolve(9, VolumeIntent::Set(-1), 31).unwrap_err().code, ReasonCode::Invalid);
    }

    #[test]
    fn limit_and_cap_modes() {
        assert_eq!(limit(14, 30, Some(24)), 24, "increase stops at the limit");
        assert_eq!(limit(28, 30, Some(24)), 28, "already above: an increase never moves it down");
        assert_eq!(limit(28, 20, Some(24)), 20, "decreases are never limited");
        assert_eq!(limit(14, 30, None), 30);
        assert_eq!(cap(14, 25, 6, CapMode::Clamp).unwrap(), 20, "the wheel trims at +6");
        assert_eq!(cap(14, 25, 6, CapMode::Strict).unwrap_err().code, ReasonCode::Capped);
        assert_eq!(cap(14, 25, 6, CapMode::Force).unwrap(), 25);
        assert_eq!(cap(14, 3, 6, CapMode::Clamp).unwrap(), 3);
    }

    #[test]
    fn strict_cap() {
        assert!(check_cap(9, 15, 6, false).is_ok());
        assert_eq!(check_cap(9, 16, 6, false).unwrap_err().code, ReasonCode::Capped);
        assert!(check_cap(9, 31, 6, true).is_ok());
        assert!(check_cap(31, 0, 6, false).is_ok(), "decreases are never limited");
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(0), Duration::from_secs(1));
        assert_eq!(backoff(3), Duration::from_secs(10));
        assert_eq!(backoff(99), Duration::from_secs(30));
    }
}
