//! The simulator reproduces the Phase 1 observations (byte level, through the driver).

use md_core::driver::Driver;
use md_core::driver::gen3::{self, Layout, Readable};
use md_core::transport::{Link, LinkEvent, Transport};
use md_sim::{Holder, SimConfig, SimWorld};
use tokio::time::{Duration, Instant, advance};

fn ch(r: Readable) -> md_core::Characteristic {
    Layout::Modern.characteristic(r)
}

#[tokio::test(start_paused = true)]
async fn single_slot_first_come_first_served() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    let t = world.transport();

    let start = Instant::now();
    let (link, _ev) = t.connect(&d).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_millis(3_500), "cold connect time");
    assert_eq!(world.holder(&d), Holder::Pc);
    assert!(!world.other_takes_slot(&d), "the holder keeps the slot");

    link.close().await;
    assert_eq!(world.holder(&d), Holder::Lingering);
    assert!(!world.other_takes_slot(&d));
    advance(Duration::from_millis(4_500)).await;
    assert!(world.other_takes_slot(&d), "slot frees ~4.5 s after close (E6)");
    let seen = t.presence(&d, Duration::from_secs(15)).await.unwrap();
    assert!(seen.control == 0 && seen.companion > 10, "slot taken: only the companion advertises");
    assert_eq!(seen.listened, Duration::from_secs(15), "no control packet: the full window");
}

#[tokio::test(start_paused = true)]
async fn connect_waits_for_the_other_device() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    assert!(world.other_takes_slot(&d));
    let t = world.transport();
    let w = world.clone();
    let d2 = d.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        w.other_leaves(&d2); // e.g. the Marshall app is closed
    });
    let start = Instant::now();
    let (_link, _ev) = t.connect(&d).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_millis(63_500));
    assert_eq!(world.holder(&d), Holder::Pc);
}

#[tokio::test(start_paused = true)]
async fn leftover_handle_lingers_35s() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    let (link, _ev) = world.transport().connect(&d).await.unwrap();
    drop(link); // forgot to close
    advance(Duration::from_secs(34)).await;
    assert!(!world.other_takes_slot(&d));
    advance(Duration::from_secs(1)).await;
    assert!(world.other_takes_slot(&d));
}

#[tokio::test(start_paused = true)]
async fn notification_rules() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    let (mut link, mut ev) = world.transport().connect(&d).await.unwrap();
    for c in Layout::Modern.notifying() {
        link.subscribe(c).await.unwrap();
    }
    // Subscribing pushes each current value once.
    assert_eq!(
        ev.recv().await,
        Some(LinkEvent::Notification { characteristic: ch(Readable::Volume), value: vec![9] })
    );
    assert_eq!(
        ev.recv().await,
        Some(LinkEvent::Notification { characteristic: ch(Readable::Source), value: vec![2] })
    );

    world.knob_set_volume(&d, 12); // silent
    link.write(ch(Readable::Volume), vec![10]).await.unwrap(); // own volume write: silent
    world.ipad_set_volume(&d, 14); // notifies
    let Some(LinkEvent::Notification { characteristic, value }) = ev.recv().await else { panic!() };
    assert_eq!((characteristic, gen3::decode_volume(&value, Some(31)).unwrap()), (ch(Readable::Volume), 14));

    link.write(ch(Readable::Source), vec![3]).await.unwrap(); // own source write notifies
    let Some(LinkEvent::Notification { value, .. }) = ev.recv().await else { panic!() };
    assert_eq!(gen3::decode_source(&value).unwrap().current, Some(md_protocol::Source::Rca));
    assert!(ev.try_recv().is_err(), "nothing else was pushed");
}

#[tokio::test(start_paused = true)]
async fn reads_and_writes_wake_standby() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    let (mut link, _ev) = world.transport().connect(&d).await.unwrap();
    advance(Duration::from_secs(600)).await;
    assert!(world.is_standby(&d));
    let v = link.read(ch(Readable::Volume)).await.unwrap();
    assert_eq!(v, vec![9]);
    assert!(!world.is_standby(&d), "a read wakes it (2026-12-21)");
    advance(Duration::from_secs(600)).await;
    link.write(ch(Readable::Volume), vec![9]).await.unwrap();
    assert!(!world.is_standby(&d), "a write wakes it");
}

#[tokio::test(start_paused = true)]
async fn a_source_write_while_waking_is_dropped() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    let (mut link, _ev) = world.transport().connect(&d).await.unwrap();
    advance(Duration::from_secs(600)).await;
    link.read(ch(Readable::Source)).await.unwrap(); // wakes it
    link.write(ch(Readable::Source), vec![3]).await.unwrap();
    assert_eq!(world.source(&d), 2, "dropped while waking");
    advance(md_sim::WAKING).await;
    link.write(ch(Readable::Source), vec![3]).await.unwrap();
    assert_eq!(world.source(&d), 3, "awake: switches");
}

#[tokio::test(start_paused = true)]
async fn forbidden_writes_are_recorded_and_refused() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    let (mut link, _ev) = world.transport().connect(&d).await.unwrap();
    assert!(link.write(ch(Readable::VolumeLimit), vec![31]).await.is_err());
    assert!(link.write(ch(Readable::Volume), vec![40]).await.is_err(), "above the limit");
    assert!(link.write(ch(Readable::Source), vec![5]).await.is_err(), "unsupported code");
    assert_eq!(world.violations(&d).len(), 1);
    assert_eq!(world.volume(&d), 9);
}

#[tokio::test(start_paused = true)]
async fn drop_right_after_connect() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    world.drop_after_connect(&d, 1);
    let t = world.transport();
    let (mut link, mut ev) = t.connect(&d).await.unwrap();
    assert!(link.services().await.is_err());
    assert_eq!(ev.recv().await, Some(LinkEvent::Dropped));
    assert_eq!(world.holder(&d), Holder::Nobody);
    let (mut link, _ev) = t.connect(&d).await.unwrap();
    assert!(link.services().await.unwrap().contains(&Layout::Modern.service()));
    assert_eq!(world.connects(&d), 2);
}

#[tokio::test(start_paused = true)]
async fn power_off_drops_the_link() {
    let world = SimWorld::new();
    let d = world.add("w3", SimConfig::woburn_iii());
    let t = world.transport();
    let (mut link, mut ev) = t.connect(&d).await.unwrap();
    world.set_power(&d, false);
    assert_eq!(ev.recv().await, Some(LinkEvent::Dropped));
    assert!(link.read(ch(Readable::Volume)).await.is_err());
    let seen = t.presence(&d, Duration::from_secs(15)).await.unwrap();
    assert_eq!((seen.control, seen.companion), (0, 0), "off: nothing advertises");
}

#[tokio::test(start_paused = true)]
async fn legacy_layout_and_extended_frame() {
    let world = SimWorld::new();
    let cfg = SimConfig {
        driver: Driver::Gen3(Layout::Legacy),
        extended_source_mask: Some(0b1101),
        ..SimConfig::woburn_iii()
    };
    let d = world.add("old", cfg);
    let (mut link, _ev) = world.transport().connect(&d).await.unwrap();
    let layout = Layout::detect(&link.services().await.unwrap()).unwrap();
    assert_eq!(layout, Layout::Legacy);
    let r = gen3::decode_source(&link.read(layout.characteristic(Readable::Source)).await.unwrap()).unwrap();
    assert_eq!(r.supported, Some(0b1101));
    let model = gen3::decode_text(&link.read(layout.characteristic(Readable::Model)).await.unwrap());
    assert_eq!(model, "Woburn III");
}
