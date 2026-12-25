//! ADR 0010 layers 2–3: connection manager and command service against the behavioural
//! simulator on tokio's paused clock (instant, deterministic). Each Phase 1 behaviour is a
//! named scenario.

use md_core::DeviceRef;
use md_core::service::CommandService;
use md_core::speaker::{Policy, SpeakerConfig};
use md_protocol::{
    Command, Data, ErrorBody, Event, LinkState, Origin, ReasonCode, Source, SpeakerKey, SpeakerSnapshot,
    VolumeChange, WaitReason,
};
use md_sim::{Holder, SimConfig, SimWorld};
use std::sync::Arc;
use tokio::time::{Duration, Instant, sleep};

fn key(s: &str) -> SpeakerKey {
    SpeakerKey::new(s).unwrap()
}

struct Rig {
    world: SimWorld,
    svc: CommandService,
    devices: Vec<DeviceRef>,
}

impl Rig {
    fn new(keys: &[&str]) -> Self {
        Self::with(keys, SimConfig::woburn_iii(), false)
    }

    fn with(keys: &[&str], cfg: SimConfig, released: bool) -> Self {
        let world = SimWorld::new();
        let mut devices = vec![];
        let mut configs = vec![];
        for k in keys {
            let device = world.add(k, cfg.clone());
            devices.push(device.clone());
            configs.push(SpeakerConfig {
                key: key(k),
                name: None,
                device,
                released,
                release_for: None,
                limit: None,
            });
        }
        let svc = CommandService::start(Arc::new(world.transport()), configs, None, Policy::default());
        Self { world, svc, devices }
    }

    fn d(&self) -> &DeviceRef {
        &self.devices[0]
    }

    fn snap(&self, k: &str) -> SpeakerSnapshot {
        self.svc.store().snapshot(&key(k)).unwrap()
    }

    async fn until(&self, k: &str, state: LinkState) {
        let give_up = Instant::now() + Duration::from_secs(600);
        while self.snap(k).link.state != state {
            assert!(Instant::now() < give_up, "{k} never reached {state:?}: {:?}", self.snap(k).link);
            sleep(Duration::from_millis(10)).await;
        }
    }

    async fn run(&self, cmd: Command) -> Result<SpeakerSnapshot, ErrorBody> {
        self.svc.execute(cmd).await.map(|Data { mut speakers, .. }| speakers.remove(0))
    }

    async fn volume(&self, change: VolumeChange, force: bool) -> Result<SpeakerSnapshot, ErrorBody> {
        self.run(Command::Volume { speaker: None, change, force, clamp: false }).await
    }

    /// Writes must only ever target volume and source.
    fn assert_safe(&self) {
        for d in &self.devices {
            assert!(self.world.violations(d).is_empty(), "{:?}", self.world.violations(d));
        }
    }
}

fn code(r: Result<SpeakerSnapshot, ErrorBody>) -> ReasonCode {
    r.expect_err("expected an error").code
}

#[tokio::test(start_paused = true)]
async fn connects_reads_state_and_never_writes() {
    let rig = Rig::new(&["living"]);
    assert_eq!(rig.snap("living").link.state, LinkState::Waiting);
    let t0 = Instant::now();
    rig.until("living", LinkState::Held).await;
    assert!(t0.elapsed() < Duration::from_secs(5), "cold connect + setup: {:?}", t0.elapsed());
    let s = rig.snap("living");
    assert_eq!(s.model.as_deref(), Some("Woburn III"));
    assert_eq!(s.firmware.as_deref(), Some("8.2.4"));
    assert_eq!(s.volume_max, Some(31));
    assert_eq!(s.sources, vec![Source::Bluetooth, Source::Aux, Source::Rca, Source::Hdmi]);
    let v = s.volume.unwrap();
    assert_eq!((v.value, v.origin, v.live), (9, Origin::Read, true));
    assert_eq!(s.source.unwrap().value, Source::Aux);
    assert!(rig.world.writes(rig.d()).is_empty(), "connecting never writes (a write wakes the speaker)");
}

#[tokio::test(start_paused = true)]
async fn relative_volume_uses_fresh_value_else_reads_first() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    let reads = rig.world.reads(rig.d());
    let s = rig.volume(VolumeChange::By(2), false).await.unwrap();
    assert_eq!(
        s.volume.as_ref().map(|v| (v.value, v.origin, v.pending)),
        Some((11, Origin::OwnWrite, false))
    );
    assert_eq!(rig.world.reads(rig.d()), reads, "fresh value: no read");
    assert_eq!(rig.world.volume(rig.d()), 11);

    // The knob changes the volume silently; after 2 s the stored value is stale.
    rig.world.knob_set_volume(rig.d(), 20);
    sleep(Duration::from_millis(2_100)).await;
    let s = rig.volume(VolumeChange::By(1), false).await.unwrap();
    assert_eq!(s.volume.unwrap().value, 21, "read first, so the knob change can't cause a jump");
    assert_eq!(rig.world.reads(rig.d()), reads + 1);
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn increase_cap_and_ranges() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    assert_eq!(code(rig.volume(VolumeChange::By(7), false).await), ReasonCode::Capped);
    assert_eq!(code(rig.volume(VolumeChange::Set(16), false).await), ReasonCode::Capped);
    assert_eq!(rig.world.volume(rig.d()), 9, "nothing written");
    assert_eq!(rig.volume(VolumeChange::Set(15), false).await.unwrap().volume.unwrap().value, 15);
    assert_eq!(rig.volume(VolumeChange::Set(31), true).await.unwrap().volume.unwrap().value, 31);
    assert_eq!(
        rig.volume(VolumeChange::Set(0), false).await.unwrap().volume.unwrap().value,
        0,
        "decrease unlimited"
    );
    assert_eq!(code(rig.volume(VolumeChange::Set(32), true).await), ReasonCode::Invalid);
    assert_eq!(rig.volume(VolumeChange::By(-3), false).await.unwrap().volume.unwrap().value, 0, "stops at 0");
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn source_switch_confirmed_by_notification() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    let mut events = rig.svc.store().subscribe();
    let s = rig.run(Command::Source { speaker: None, source: Source::Rca }).await.unwrap();
    assert_eq!(s.source.as_ref().unwrap().value, Source::Rca);
    assert_eq!(rig.world.source(rig.d()), 3);
    // The pending value is followed by the speaker's own notification.
    let confirmed = loop {
        if let Event::Speaker { speaker } = events.recv().await.unwrap()
            && let Some(src) = speaker.source
            && !src.pending
            && src.origin == Origin::Notification
        {
            break src.value;
        }
    };
    assert_eq!(confirmed, Source::Rca);
    let s = rig.run(Command::Source { speaker: None, source: Source::Hdmi }).await.unwrap();
    assert_eq!((s.source.unwrap().value, rig.world.source(rig.d())), (Source::Hdmi, 5));
    assert_eq!(
        code(rig.run(Command::Source { speaker: None, source: Source::HdmiEarc }).await),
        ReasonCode::Unsupported
    );
    rig.assert_safe();
}

/// Waits for the source to settle (not pending) and returns it with any error seen meanwhile.
async fn settled_source(events: &mut tokio::sync::broadcast::Receiver<Event>) -> (Source, Option<String>) {
    let mut error = None;
    loop {
        match events.recv().await.unwrap() {
            Event::Error { error: e, .. } => error = Some(e.message),
            Event::Speaker { speaker } => {
                if let Some(src) = speaker.source
                    && !src.pending
                {
                    return (src.value, error);
                }
            }
            _ => {}
        }
    }
}

#[tokio::test(start_paused = true)]
async fn source_switch_from_standby_is_sent_again() {
    // A Woburn III in standby wakes on the first source write but drops it.
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    tokio::time::advance(Duration::from_secs(601)).await;
    assert!(rig.world.is_standby(rig.d()));
    let mut events = rig.svc.store().subscribe();
    let s = rig.run(Command::Source { speaker: None, source: Source::Rca }).await.unwrap();
    assert!(s.source.as_ref().unwrap().pending);
    let (value, error) = settled_source(&mut events).await;
    assert_eq!((value, error), (Source::Rca, None));
    assert_eq!(rig.world.source(rig.d()), 3);
    let source_writes = rig.world.writes(rig.d()).iter().filter(|(_, v)| v == &vec![3]).count();
    assert_eq!(source_writes, 2, "the dropped write was sent once more");
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn source_switch_that_never_happens_is_reported() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    rig.world.ignore_source_writes(rig.d(), 5);
    let mut events = rig.svc.store().subscribe();
    rig.run(Command::Source { speaker: None, source: Source::Rca }).await.unwrap();
    let (value, error) = settled_source(&mut events).await;
    assert_eq!(value, Source::Aux, "shows the input the speaker stayed on");
    assert!(error.unwrap().contains("not confirmed"));
    let source_writes = rig.world.writes(rig.d()).iter().filter(|(_, v)| v == &vec![3]).count();
    assert_eq!(source_writes, 2, "one resend, then it gives up");
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn unknown_model_is_read_only() {
    let cfg = SimConfig { model: "Stanmore III".into(), ..SimConfig::woburn_iii() };
    let rig = Rig::with(&["shelf"], cfg, false);
    rig.until("shelf", LinkState::Held).await;
    assert_eq!(rig.snap("shelf").volume.unwrap().value, 9, "values are still shown");
    assert_eq!(code(rig.volume(VolumeChange::By(1), false).await), ReasonCode::Unsupported);
    assert_eq!(
        code(rig.run(Command::Source { speaker: None, source: Source::Aux }).await),
        ReasonCode::Unsupported
    );
    assert!(rig.world.writes(rig.d()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn command_during_cold_connect_waits_and_applies() {
    let rig = Rig::new(&["living"]);
    let t0 = Instant::now();
    let s = rig.volume(VolumeChange::By(1), false).await.unwrap();
    assert_eq!(s.volume.unwrap().value, 10);
    assert!(t0.elapsed() < Duration::from_secs(8));
}

#[tokio::test(start_paused = true)]
async fn rapid_repeats_merge_while_connecting() {
    let rig = Arc::new(Rig::new(&["living"]));
    let mut tasks = vec![];
    for _ in 0..3 {
        let rig = rig.clone();
        tasks.push(tokio::spawn(async move { rig.volume(VolumeChange::By(1), false).await }));
        sleep(Duration::from_millis(100)).await;
    }
    for t in tasks {
        assert_eq!(t.await.unwrap().unwrap().volume.unwrap().value, 12, "every caller gets the final value");
    }
    assert_eq!(rig.world.writes(rig.d()).len(), 1, "one write for three presses");
}

#[tokio::test(start_paused = true)]
async fn in_use_is_diagnosed_but_never_rejects_early() {
    let rig = Rig::with(&["living"], SimConfig::woburn_iii(), true); // released: the other device wins
    assert!(rig.world.other_takes_slot(rig.d()));
    rig.run(Command::Resume { speaker: None }).await.unwrap();
    // First command: the 15 s scan hasn't finished at the 8 s deadline, so no claim is made.
    let t0 = Instant::now();
    assert_eq!(code(rig.volume(VolumeChange::By(-1), false).await), ReasonCode::Unreachable);
    assert_eq!(t0.elapsed(), Duration::from_secs(8), "never rejected before its deadline");
    sleep(Duration::from_secs(8)).await; // the scan completes (15 s, no control packet)
    assert_eq!(rig.snap("living").link.reason, Some(WaitReason::InUse));
    // With the diagnosis established, a command still waits its full deadline, then names it.
    let t1 = Instant::now();
    let e = rig.volume(VolumeChange::By(-1), false).await.unwrap_err();
    assert_eq!((e.code, t1.elapsed()), (ReasonCode::InUse, Duration::from_secs(8)));
    assert!(e.message.contains("probably"), "{}", e.message);
    // The other device leaves (Marshall app closed): the waiting PC takes over by itself.
    rig.world.other_leaves(rig.d());
    rig.until("living", LinkState::Held).await;
    assert_eq!(rig.world.holder(rig.d()), Holder::Pc);
    assert_eq!(rig.world.volume(rig.d()), 9, "no rejected or expired command was applied");
}

#[tokio::test(start_paused = true)]
async fn deadline_then_never_applied() {
    let rig = Rig::new(&["living"]);
    rig.world.set_power(rig.d(), false);
    let t0 = Instant::now();
    assert_eq!(code(rig.volume(VolumeChange::By(2), false).await), ReasonCode::Unreachable);
    assert_eq!(t0.elapsed(), Duration::from_secs(8), "uncertain: wait, don't fail early");
    sleep(Duration::from_secs(8)).await; // scan done: nothing heard
    assert_eq!(rig.snap("living").link.reason, Some(WaitReason::NotSeen));
    rig.world.set_power(rig.d(), true);
    rig.until("living", LinkState::Held).await;
    sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.world.volume(rig.d()), 9, "the expired command was never applied");
    assert!(rig.world.writes(rig.d()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn release_frees_the_slot_until_resume() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    let s = rig.run(Command::Release { speaker: None, for_secs: None }).await.unwrap();
    assert_eq!(s.link.state, LinkState::Released);
    assert!(!s.volume.unwrap().live, "last known value, greyed");
    assert_eq!(code(rig.volume(VolumeChange::By(1), false).await), ReasonCode::Released);
    sleep(Duration::from_millis(4_500)).await;
    assert!(rig.world.other_takes_slot(rig.d()), "slot free ~4.5 s after release");
    sleep(Duration::from_secs(3_600)).await;
    assert_eq!(rig.snap("living").link.state, LinkState::Released, "no silent take-back");
    rig.world.other_leaves(rig.d());
    rig.run(Command::Resume { speaker: None }).await.unwrap();
    rig.until("living", LinkState::Held).await;
}

#[tokio::test(start_paused = true)]
async fn timed_release_expires_to_waiting() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    let s = rig.run(Command::Release { speaker: None, for_secs: Some(1_800) }).await.unwrap();
    assert_eq!(s.link.resume_in_secs, Some(1_800));
    sleep(Duration::from_secs(1_799)).await;
    assert_eq!(rig.snap("living").link.state, LinkState::Released);
    rig.until("living", LinkState::Held).await;
    assert_eq!(
        code(rig.run(Command::Release { speaker: None, for_secs: Some(0) }).await),
        ReasonCode::Invalid
    );
}

#[tokio::test(start_paused = true)]
async fn link_drop_recovers_and_drop_after_connect_is_silent() {
    let rig = Rig::new(&["living"]);
    rig.world.drop_after_connect(rig.d(), 2);
    rig.until("living", LinkState::Held).await;
    assert_eq!(rig.world.connects(rig.d()), 3, "two silent retries");
    rig.world.drop_link(rig.d());
    rig.until("living", LinkState::Waiting).await;
    rig.until("living", LinkState::Held).await;
    assert_eq!(rig.volume(VolumeChange::By(1), false).await.unwrap().volume.unwrap().value, 10);
}

#[tokio::test(start_paused = true)]
async fn notifications_update_state() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    rig.world.ipad_set_volume(rig.d(), 14);
    rig.world.external_set_source(rig.d(), 0);
    sleep(Duration::from_millis(10)).await;
    let s = rig.snap("living");
    assert_eq!(s.volume.map(|v| (v.value, v.origin)), Some((14, Origin::Notification)));
    assert_eq!(s.source.map(|v| v.value), Some(Source::Bluetooth));
}

#[tokio::test(start_paused = true)]
async fn status_refresh_reads_plain_status_does_not() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    rig.world.knob_set_volume(rig.d(), 4);
    let s = rig.run(Command::Status { speaker: None, refresh: false }).await.unwrap();
    assert_eq!(s.volume.unwrap().value, 9);
    let s = rig.run(Command::Status { speaker: None, refresh: true }).await.unwrap();
    assert_eq!(s.volume.unwrap().value, 4, "flyout open / CLI status reads the knob position");
    assert!(rig.world.writes(rig.d()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn speakers_are_isolated_and_staggered() {
    let rig = Rig::new(&["desk", "living"]);
    rig.world.set_power(&rig.devices[0], false); // desk is off
    rig.until("living", LinkState::Held).await;
    assert_eq!(rig.snap("desk").link.state, LinkState::Waiting);
    let r = rig
        .run(Command::Volume {
            speaker: Some(key("living")),
            change: VolumeChange::By(1),
            force: false,
            clamp: false,
        })
        .await;
    assert_eq!(r.unwrap().volume.unwrap().value, 10);
    // No default with two speakers.
    assert_eq!(code(rig.volume(VolumeChange::By(1), false).await), ReasonCode::Invalid);
    let r = rig.run(Command::Status { speaker: Some(key("nope")), refresh: false }).await;
    assert_eq!(code(r), ReasonCode::Invalid);
}

#[tokio::test(start_paused = true)]
async fn only_one_speaker_connecting_at_a_time() {
    let rig = Rig::new(&["a", "b"]);
    let mut both_connecting = false;
    let give_up = Instant::now() + Duration::from_secs(60);
    while !(rig.snap("a").link.state == LinkState::Held && rig.snap("b").link.state == LinkState::Held) {
        both_connecting |= rig.snap("a").link.state == LinkState::Connecting
            && rig.snap("b").link.state == LinkState::Connecting;
        assert!(Instant::now() < give_up);
        sleep(Duration::from_millis(5)).await;
    }
    assert!(!both_connecting);
}

#[tokio::test(start_paused = true)]
async fn shutdown_closes_links() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    rig.svc.shutdown().await;
    assert_eq!(rig.world.holder(rig.d()), Holder::Lingering, "closed cleanly, slot frees in ~4.5 s");
    sleep(Duration::from_millis(4_500)).await;
    assert_eq!(rig.world.holder(rig.d()), Holder::Nobody);
}

#[tokio::test(start_paused = true)]
async fn subscribe_echo_never_overrides_a_newer_read() {
    let rig = Rig::new(&["living"]);
    // Link up at 3.5 s, subscriptions echo 9, then a silent knob turn before the volume read.
    let (world, d) = (rig.world.clone(), rig.d().clone());
    tokio::spawn(async move {
        sleep(Duration::from_millis(3_550)).await;
        world.knob_set_volume(&d, 12);
    });
    rig.until("living", LinkState::Held).await;
    sleep(Duration::from_millis(50)).await;
    let v = rig.snap("living").volume.unwrap();
    assert_eq!((v.value, v.origin), (12, Origin::Read));
}

// --- Coalescing safety (review 2026-12-19) ------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn merged_command_past_its_own_deadline_is_never_applied() {
    let rig = Arc::new(Rig::new(&["living"]));
    rig.world.set_power(rig.d(), false);
    let first = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.volume(VolumeChange::By(1), false).await })
    };
    sleep(Duration::from_secs(5)).await;
    let second = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.volume(VolumeChange::By(1), false).await })
    };
    // Powered on at 7 s: held at ~11 s, after the first command's deadline (8 s), before the
    // second's (13 s).
    sleep(Duration::from_secs(2)).await;
    rig.world.set_power(rig.d(), true);
    assert_eq!(code(first.await.unwrap()), ReasonCode::Unreachable);
    assert_eq!(second.await.unwrap().unwrap().volume.unwrap().value, 10, "only the live +1 applies");
    assert_eq!(rig.world.volume(rig.d()), 10);
    assert_eq!(rig.world.writes(rig.d()).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn merged_total_respects_the_cap() {
    let rig = Arc::new(Rig::new(&["living"]));
    let mut tasks = vec![];
    for _ in 0..4 {
        let rig = rig.clone();
        tasks.push(tokio::spawn(async move { rig.volume(VolumeChange::By(2), false).await }));
        sleep(Duration::from_millis(50)).await;
    }
    for t in tasks {
        assert_eq!(code(t.await.unwrap()), ReasonCode::Capped, "+8 merged exceeds +6");
    }
    assert_eq!(rig.world.volume(rig.d()), 9);
    assert!(rig.world.writes(rig.d()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn force_never_lifts_the_cap_for_merged_commands() {
    let rig = Arc::new(Rig::new(&["living"]));
    let unforced = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.volume(VolumeChange::By(7), false).await })
    };
    sleep(Duration::from_millis(50)).await;
    let forced = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.volume(VolumeChange::By(1), true).await })
    };
    assert_eq!(code(unforced.await.unwrap()), ReasonCode::Capped);
    assert_eq!(forced.await.unwrap().unwrap().volume.unwrap().value, 10);
    assert_eq!(rig.world.volume(rig.d()), 10, "the +7 never rode on the forced +1");
}

/// ADR 0008 amendment: an acknowledged write counts as the speaker's state for 1 s (rapid
/// wheel clicks skip the read); after that a relative change reads first again.
#[tokio::test(start_paused = true)]
async fn write_ack_counts_for_one_second() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    let s = rig.volume(VolumeChange::By(1), false).await.unwrap();
    assert_eq!(s.volume.map(|v| (v.value, v.origin)), Some((10, Origin::OwnWrite)));
    let reads = rig.world.reads(rig.d());
    let s = rig.volume(VolumeChange::By(1), false).await.unwrap();
    assert_eq!(s.volume.unwrap().value, 11);
    assert_eq!(rig.world.reads(rig.d()), reads, "within a second of our write: no read");

    rig.world.knob_set_volume(rig.d(), 20); // silent knob turn
    tokio::time::advance(md_core::rules::OWN_WRITE_FRESH_FOR + Duration::from_millis(10)).await;
    let s = rig.volume(VolumeChange::By(1), false).await.unwrap();
    assert_eq!(s.volume.unwrap().value, 21, "after a second it reads first and sees the knob");
    assert_eq!(rig.world.reads(rig.d()), reads + 1);
}

/// Drains every event sent so far (the store sends synchronously, so after an awaited command
/// all of its events are already in the channel).
fn drain(rx: &mut tokio::sync::broadcast::Receiver<Event>) -> Vec<SpeakerSnapshot> {
    let mut out = vec![];
    while let Ok(ev) = rx.try_recv() {
        if let Event::Speaker { speaker } = ev {
            out.push(speaker);
        }
    }
    out
}

#[tokio::test(start_paused = true)]
async fn one_event_per_state_change() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    let mut events = rig.svc.store().subscribe();

    // Source: pending, then confirmed by the notification. Never the same state twice.
    rig.run(Command::Source { speaker: None, source: Source::Rca }).await.unwrap();
    sleep(Duration::from_secs(3)).await; // past the confirm window
    let seen: Vec<_> =
        drain(&mut events).into_iter().map(|s| s.source.map(|v| (v.value, v.origin, v.pending))).collect();
    assert_eq!(
        seen,
        vec![Some((Source::Rca, Origin::OwnWrite, true)), Some((Source::Rca, Origin::Notification, false))],
        "pending then confirmed, once each"
    );

    // Absolute volume (no freshness read needed): pending, then acknowledged.
    rig.volume(VolumeChange::Set(8), false).await.unwrap();
    let seen: Vec<_> =
        drain(&mut events).into_iter().map(|s| s.volume.map(|v| (v.value, v.origin, v.pending))).collect();
    assert!(seen.windows(2).all(|w| w[0] != w[1]), "no repeated state: {seen:?}");
    assert_eq!(seen.last().unwrap(), &Some((8, Origin::OwnWrite, false)));

    // A refresh that reads what is already known (origin read) changes nothing visible.
    rig.run(Command::Status { speaker: None, refresh: true }).await.unwrap();
    drain(&mut events);
    rig.run(Command::Status { speaker: None, refresh: true }).await.unwrap();
    assert!(drain(&mut events).is_empty(), "a refresh with no change sends no event");

    // Same target as current: no write, no event.
    rig.volume(VolumeChange::Set(8), false).await.unwrap();
    assert!(drain(&mut events).is_empty());
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn status_refresh_while_waiting_answers_at_once_and_explains_later() {
    let rig = Rig::with(&["living"], SimConfig::woburn_iii(), true);
    rig.world.set_power(rig.d(), false);
    rig.run(Command::Resume { speaker: None }).await.unwrap();
    let mut events = rig.svc.store().subscribe();
    let t0 = Instant::now();
    let s = rig.run(Command::Status { speaker: None, refresh: true }).await.unwrap();
    assert_eq!(t0.elapsed(), Duration::ZERO, "status never waits for a scan");
    assert_eq!(s.link.reason, None);
    // The diagnosis follows as an event when the scan ends.
    let reason = loop {
        if let Event::Speaker { speaker } = events.recv().await.unwrap()
            && speaker.link.reason.is_some()
        {
            break speaker.link.reason;
        }
    };
    assert_eq!(reason, Some(WaitReason::NotSeen), "off is never claimed as fact");
    assert_eq!(t0.elapsed(), Duration::from_secs(15));
    // On again: the agent connects by itself.
    rig.world.set_power(rig.d(), true);
    rig.until("living", LinkState::Held).await;
    assert_eq!(rig.snap("living").link.reason, None);
}

#[tokio::test(start_paused = true)]
async fn our_own_lingering_link_is_not_reported_as_another_device() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    // Release then resume at once: our closed link keeps the slot ~4.5 s, so only the companion
    // advertises. That must not be blamed on another device.
    rig.run(Command::Release { speaker: None, for_secs: None }).await.unwrap();
    assert_eq!(rig.world.holder(rig.d()), Holder::Lingering);
    rig.run(Command::Resume { speaker: None }).await.unwrap();
    rig.run(Command::Status { speaker: None, refresh: true }).await.unwrap();
    // Linger (4.5 s) + cold connect (3.5 s) is the whole 8 s deadline, so give it a moment.
    sleep(Duration::from_secs(2)).await;
    assert_eq!(
        rig.volume(VolumeChange::By(-1), false).await.unwrap().volume.unwrap().value,
        8,
        "waits, then applies"
    );
    assert_ne!(rig.snap("living").link.reason, Some(WaitReason::InUse), "never blamed on another device");
    rig.assert_safe();
}

// --- Phase 3 D1: wheel, volume limit, live settings, add and forget ---------------------------

fn wheel(by: i16) -> Command {
    Command::Volume { speaker: None, change: VolumeChange::By(by), force: false, clamp: true }
}

fn settings(limit: Option<u8>) -> md_core::speaker::Settings {
    md_core::speaker::Settings { name: None, limit, volume_cap: 6 }
}

#[tokio::test(start_paused = true)]
async fn wheel_clamps_and_the_limit_stops_increases() {
    let rig = Rig::new(&["living"]);
    rig.until("living", LinkState::Held).await;
    let s = rig.svc.configure(&key("living"), settings(Some(12))).await.unwrap();
    assert_eq!(s.volume_limit, Some(12));
    assert_eq!(rig.run(wheel(10)).await.unwrap().volume.unwrap().value, 12, "stops at the limit");

    rig.svc.configure(&key("living"), settings(None)).await.unwrap();
    assert_eq!(rig.run(wheel(10)).await.unwrap().volume.unwrap().value, 18, "trimmed to +6, no error");

    rig.svc.configure(&key("living"), settings(Some(20))).await.unwrap();
    assert_eq!(
        rig.volume(VolumeChange::Set(31), true).await.unwrap().volume.unwrap().value,
        20,
        "force keeps the limit"
    );

    // Above the limit (the knob): an increase never moves it down; decreases work.
    rig.world.knob_set_volume(rig.d(), 25);
    sleep(Duration::from_millis(2_100)).await;
    assert_eq!(rig.run(wheel(1)).await.unwrap().volume.unwrap().value, 25);
    assert_eq!(rig.run(wheel(-1)).await.unwrap().volume.unwrap().value, 24);
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn wheel_while_connecting_adds_up_to_one_capped_change() {
    let rig = Rig::new(&["living"]);
    assert_eq!(rig.snap("living").link.state, LinkState::Waiting);
    let (a, b, c, d, e, f, g, h) = tokio::join!(
        rig.run(wheel(1)),
        rig.run(wheel(1)),
        rig.run(wheel(1)),
        rig.run(wheel(1)),
        rig.run(wheel(1)),
        rig.run(wheel(1)),
        rig.run(wheel(1)),
        rig.run(wheel(1)),
    );
    for r in [a, b, c, d, e, f, g, h] {
        assert_eq!(r.unwrap().volume.unwrap().value, 15, "one merged change: 9 + 8, trimmed to +6");
    }
    assert_eq!(rig.world.writes(rig.d()).len(), 1);
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn speakers_are_added_and_forgotten_while_running() {
    let rig = Rig::new(&["living"]);
    let desk = rig.world.add("desk", SimConfig::woburn_iii());
    let cfg = SpeakerConfig {
        key: key("desk"),
        name: Some("Desk".into()),
        device: desk.clone(),
        released: false,
        release_for: None,
        limit: Some(20),
    };
    let s = rig.svc.add(cfg.clone()).unwrap();
    assert_eq!((s.name.as_str(), s.volume_limit), ("Desk", Some(20)));
    assert_eq!(code(rig.svc.add(cfg).map(|_| rig.snap("desk"))), ReasonCode::Invalid, "key in use");
    rig.until("desk", LinkState::Held).await;
    assert_eq!(rig.world.holder(&desk), Holder::Pc);

    let mut events = rig.svc.store().subscribe();
    rig.svc.forget(&key("desk")).await.unwrap();
    assert!(rig.svc.store().snapshot(&key("desk")).is_none());
    assert_ne!(rig.world.holder(&desk), Holder::Pc, "the link is closed, the slot frees");
    let removed = loop {
        if let Event::SpeakerRemoved { speaker } = events.recv().await.unwrap() {
            break speaker;
        }
    };
    assert_eq!(removed, key("desk"));
    assert_eq!(rig.svc.keys(), vec![key("living")]);
    assert_eq!(code(rig.svc.forget(&key("desk")).await.map(|()| rig.snap("living"))), ReasonCode::Invalid);
}

// --- Gen II (Acton II, Phase 4 A1) -------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn acton_ii_connects_with_the_gen2_driver() {
    let rig = Rig::with(&["desk"], SimConfig::acton_ii(), false);
    rig.until("desk", LinkState::Held).await;
    let s = rig.snap("desk");
    assert_eq!(s.model.as_deref(), Some("ACTON II"));
    assert_eq!(s.firmware.as_deref(), Some("7.1.9(230810)"));
    assert_eq!(s.volume_max, Some(32), "range per model: Gen II has no limit register");
    assert_eq!(s.sources, vec![Source::Bluetooth, Source::Aux]);
    assert_eq!(s.volume.unwrap().value, 13);
    assert_eq!(s.source.unwrap().value, Source::Aux);
    assert!(rig.world.writes(rig.d()).is_empty(), "connecting never writes");
}

#[tokio::test(start_paused = true)]
async fn acton_ii_volume_range_and_cap() {
    let rig = Rig::with(&["desk"], SimConfig::acton_ii(), false);
    rig.until("desk", LinkState::Held).await;
    assert_eq!(rig.volume(VolumeChange::By(-2), false).await.unwrap().volume.unwrap().value, 11);
    assert_eq!(rig.world.volume(rig.d()), 11);
    assert_eq!(rig.volume(VolumeChange::Set(32), true).await.unwrap().volume.unwrap().value, 32);
    assert_eq!(code(rig.volume(VolumeChange::Set(33), true).await), ReasonCode::Invalid);
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn acton_ii_source_switch_uses_command_codes() {
    let rig = Rig::with(&["desk"], SimConfig::acton_ii(), false);
    rig.until("desk", LinkState::Held).await;
    let mut events = rig.svc.store().subscribe();
    rig.run(Command::Source { speaker: None, source: Source::Bluetooth }).await.unwrap();
    let confirmed = loop {
        if let Event::Speaker { speaker } = events.recv().await.unwrap()
            && let Some(src) = speaker.source
            && !src.pending
            && src.origin == Origin::Notification
        {
            break src.value;
        }
    };
    assert_eq!(confirmed, Source::Bluetooth);
    assert_eq!(rig.world.source(rig.d()), 0x03, "status reads BT");
    rig.run(Command::Source { speaker: None, source: Source::Aux }).await.unwrap();
    assert_eq!(rig.world.source(rig.d()), 0x01, "status reads AUX");
    let writes: Vec<Vec<u8>> = rig.world.writes(rig.d()).into_iter().map(|(_, v)| v).collect();
    assert_eq!(writes, [vec![0x0c], vec![0x0d]], "only the source command codes");
    assert_eq!(
        code(rig.run(Command::Source { speaker: None, source: Source::Rca }).await),
        ReasonCode::Unsupported,
        "the Acton II has no RCA"
    );
    rig.assert_safe();
}

#[tokio::test(start_paused = true)]
async fn acton_ii_knob_turns_arrive_without_a_read() {
    let rig = Rig::with(&["desk"], SimConfig::acton_ii(), false);
    rig.until("desk", LinkState::Held).await;
    let reads = rig.world.reads(rig.d());
    rig.world.knob_set_volume(rig.d(), 20);
    sleep(Duration::from_millis(50)).await;
    let v = rig.snap("desk").volume.unwrap();
    assert_eq!((v.value, v.origin), (20, Origin::Notification));
    assert_eq!(rig.world.reads(rig.d()), reads);
}

#[tokio::test(start_paused = true)]
async fn unknown_gen2_model_is_read_only() {
    let cfg = SimConfig { model: "STANMORE II".into(), ..SimConfig::acton_ii() };
    let rig = Rig::with(&["shelf"], cfg, false);
    rig.until("shelf", LinkState::Held).await;
    assert_eq!(rig.snap("shelf").volume.unwrap().value, 13, "values are still shown");
    assert_eq!(code(rig.volume(VolumeChange::By(-1), false).await), ReasonCode::Unsupported);
    assert_eq!(
        code(rig.run(Command::Source { speaker: None, source: Source::Bluetooth }).await),
        ReasonCode::Unsupported
    );
    assert!(rig.world.writes(rig.d()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn mixed_generations_run_side_by_side() {
    let world = SimWorld::new();
    let living = world.add("living", SimConfig::woburn_iii());
    let desk = world.add("desk", SimConfig::acton_ii());
    let cfg = |k: &str, device: DeviceRef| SpeakerConfig {
        key: key(k),
        name: None,
        device,
        released: false,
        release_for: None,
        limit: None,
    };
    let svc = CommandService::start(
        Arc::new(world.transport()),
        vec![cfg("living", living.clone()), cfg("desk", desk.clone())],
        None,
        Policy::default(),
    );
    let give_up = Instant::now() + Duration::from_secs(60);
    while ["living", "desk"]
        .iter()
        .any(|k| svc.store().snapshot(&key(k)).unwrap().link.state != LinkState::Held)
    {
        assert!(Instant::now() < give_up);
        sleep(Duration::from_millis(10)).await;
    }
    for (k, change) in [("living", -1), ("desk", -1)] {
        svc.execute(Command::Volume {
            speaker: Some(key(k)),
            change: VolumeChange::By(change),
            force: false,
            clamp: false,
        })
        .await
        .unwrap();
    }
    assert_eq!((world.volume(&living), world.volume(&desk)), (8, 12));
    assert!(world.violations(&living).is_empty() && world.violations(&desk).is_empty());
}
