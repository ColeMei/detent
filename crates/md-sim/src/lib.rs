//! Behavioural simulated speaker (ADR 0010): verified Woburn III behaviour (fw 8.2.4) and the
//! Acton II differences (fw 7.1.9, Gen II) behind the transport seam, for tests and for running
//! the agent without hardware.
//!
//! Modelled (Phase 1 evidence, `docs/hardware/compatibility.md`):
//! - one control slot, first come first served; another device can hold it;
//! - cold connect takes seconds; a link can drop right after connecting;
//! - subscribing pushes the current value once; iPad/app volume and any source change notify,
//!   knob turns and our own volume writes don't;
//! - standby after 10 min unused; reads and writes wake it (reads corrected 2026-12-21), and a
//!   Woburn III drops a source write that arrives while it is waking (the first second);
//! - the slot frees ~4.5 s after every handle is closed, ~35 s if one is left open;
//! - only volume and source are writable; any other write is recorded as a violation.
//!
//! Acton II (Phase 4 A0): service `FE8F`, no volume limit register (range 0–32), source written
//! as a command code and read back as a different status code, knob turns notify, no Fast Pair
//! companion advert. Its slot, standby and linger behaviour are not measured and use the
//! Woburn III values.
//!
//! All timing uses `tokio::time`, so tests with a paused clock are instant and deterministic.
//! Change this model only together with `compatibility.md` when hardware evidence changes.

use md_core::driver::{Driver, Readable, gen2, gen3};
use md_core::transport::{Events, Link, LinkEvent, Sighting, Transport, TransportError};
use md_core::{Characteristic, DeviceRef, Uuid};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{Duration, Instant, sleep, sleep_until};

/// Static properties and timings of one simulated unit.
#[derive(Debug, Clone)]
pub struct SimConfig {
    pub model: String,
    pub firmware: String,
    pub driver: Driver,
    pub volume: u8,
    /// Top of the volume range (Gen III: also the limit register's value).
    pub volume_limit: u8,
    /// Source as read back (Gen III: the source code; Gen II: status byte 0).
    pub source: u8,
    /// Source codes the unit accepts as writes (Gen II: command codes).
    pub source_codes: Vec<u8>,
    /// Physical knob turns notify (Gen II) or change the register silently (Gen III).
    pub knob_notifies: bool,
    /// A Fast Pair companion advert is present whenever the unit is on (Gen III).
    pub companion: bool,
    /// If set, source reads return the extended frame with this supported mask.
    pub extended_source_mask: Option<u16>,
    pub connect_delay: Duration,
    pub read_latency: Duration,
    pub write_latency: Duration,
    pub release_linger: Duration,
    pub leftover_linger: Duration,
    pub standby_after: Duration,
    /// A source write that arrives in standby or while waking ([`WAKING`]) is acknowledged but
    /// dropped (Woburn III fw 8.2.4, 2026-12-21: no switch, no notification; a later write
    /// switches).
    pub standby_drops_source: bool,
}

impl SimConfig {
    /// Woburn III fw 8.2.4 as measured in Phase 1.
    pub fn woburn_iii() -> Self {
        Self {
            model: "Woburn III".into(),
            firmware: "8.2.4".into(),
            driver: Driver::Gen3(gen3::Layout::Modern),
            volume: 9,
            volume_limit: 31,
            source: 2,
            source_codes: vec![0, 2, 3, 5],
            knob_notifies: false,
            companion: true,
            extended_source_mask: None,
            connect_delay: Duration::from_millis(3_500),
            read_latency: Duration::from_millis(120),
            write_latency: Duration::from_millis(150),
            release_linger: Duration::from_millis(4_500),
            leftover_linger: Duration::from_secs(35),
            standby_after: Duration::from_secs(600),
            standby_drops_source: true,
        }
    }

    /// Acton II fw 7.1.9 as measured in Phase 4 A0 (unmeasured timings from the Woburn III).
    pub fn acton_ii() -> Self {
        Self {
            model: "ACTON II".into(),
            firmware: "7.1.9(230810)".into(),
            driver: Driver::Gen2,
            volume: 13,
            volume_limit: 32,
            source: 0x01, // AUX
            source_codes: vec![0x0c, 0x0d],
            knob_notifies: true,
            companion: false,
            extended_source_mask: None,
            connect_delay: Duration::from_millis(3_300),
            write_latency: Duration::from_millis(30),
            standby_drops_source: false, // not measured
            ..Self::woburn_iii()
        }
    }

    /// Same behaviour, short timings, for interactive development and end-to-end tests.
    pub fn fast(mut self) -> Self {
        self.connect_delay = Duration::from_millis(50);
        self.read_latency = Duration::from_millis(5);
        self.write_latency = Duration::from_millis(5);
        self.release_linger = Duration::from_millis(100);
        self.leftover_linger = Duration::from_millis(500);
        self
    }
}

/// The source value a write leaves in the register (Gen II: command code → status code).
fn read_back(driver: Driver, code: u8) -> u8 {
    match driver {
        Driver::Gen3(_) => code,
        Driver::Gen2 => md_protocol::Source::NAMED
            .into_iter()
            .find(|s| gen2::command_code(*s) == Some(code))
            .and_then(gen2::status_code)
            .expect("accepted Gen II command has a status code"),
    }
}

/// Who holds the control slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Nobody,
    Pc,
    Other,
    /// Freed by the PC, still lingering.
    Lingering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Free,
    Pc { session: u64 },
    Other,
    Lingering { until: Instant },
}

#[derive(Debug)]
struct Unit {
    cfg: SimConfig,
    powered: bool,
    volume: u8,
    source: u8,
    slot: Slot,
    /// Last read or write: standby counts from here.
    last_write: Instant,
    /// When the speaker last woke from standby.
    woke_at: Option<Instant>,
    events: Option<(u64, UnboundedSender<LinkEvent>)>,
    subscribed: Vec<Characteristic>,
    drops_after_connect: u32,
    /// Test hook: source writes still to be ignored (acknowledged, no effect).
    ignore_source_writes: u32,
    writes: Vec<(Characteristic, Vec<u8>)>,
    violations: Vec<String>,
    connects: u32,
    reads: u32,
    /// The PC has reserved the slot but the link forms only at this instant; until then the
    /// speaker still advertises its control identity.
    link_forms_at: Option<Instant>,
}

/// How long a speaker woken from standby drops source writes (measured: a write ~0.3 s after
/// the waking read was dropped, one 2 s later switched).
pub const WAKING: Duration = Duration::from_secs(1);

impl Unit {
    /// Any access: wakes the speaker from standby and restarts its standby timer.
    fn touch(&mut self) {
        if self.powered && self.last_write.elapsed() >= self.cfg.standby_after {
            self.woke_at = Some(Instant::now());
        }
        self.last_write = Instant::now();
    }

    fn expire_linger(&mut self) {
        if let Slot::Lingering { until } = self.slot
            && Instant::now() >= until
        {
            self.slot = Slot::Free;
        }
    }

    fn session_alive(&self, session: u64) -> bool {
        self.slot == Slot::Pc { session }
    }

    fn notify(&self, reg: Readable) {
        let Some(ch) = self.cfg.driver.characteristic(reg) else { return };
        if let Some((_, tx)) = &self.events
            && self.subscribed.contains(&ch)
        {
            let _ = tx.send(LinkEvent::Notification { characteristic: ch, value: self.value(reg) });
        }
    }

    fn value(&self, reg: Readable) -> Vec<u8> {
        match reg {
            Readable::Volume => vec![self.volume],
            Readable::VolumeLimit => vec![self.cfg.volume_limit],
            // Status: source, play state (stopped on BT, as seen), then constant bytes.
            Readable::Source if self.cfg.driver == Driver::Gen2 => {
                vec![self.source, if self.source == 0x03 { 0x02 } else { 0x00 }, 0, 1, 1]
            }
            Readable::Source => match self.cfg.extended_source_mask {
                Some(mask) => {
                    let [hi, lo] = mask.to_be_bytes();
                    vec![0xfe, 0, 0, hi, lo, self.source]
                }
                None => vec![self.source],
            },
            Readable::Model => self.cfg.model.clone().into_bytes(),
            Readable::Firmware => self.cfg.firmware.clone().into_bytes(),
        }
    }

    /// The PC link goes away without a close (power off, range, takeover).
    fn drop_pc_link(&mut self) {
        if let Some((_, tx)) = self.events.take() {
            let _ = tx.send(LinkEvent::Dropped);
        }
        self.subscribed.clear();
        if matches!(self.slot, Slot::Pc { .. }) {
            self.slot = Slot::Free;
        }
    }
}

#[derive(Debug)]
struct Inner {
    units: Mutex<HashMap<String, Unit>>,
    changed: Notify,
    next_session: AtomicU64,
}

/// The simulated radio environment: units plus the "other devices" around them.
#[derive(Debug, Clone)]
pub struct SimWorld {
    inner: Arc<Inner>,
}

impl Default for SimWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl SimWorld {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                units: Mutex::new(HashMap::new()),
                changed: Notify::new(),
                next_session: AtomicU64::new(1),
            }),
        }
    }

    /// Adds a powered, free unit and returns its device reference.
    pub fn add(&self, id: &str, cfg: SimConfig) -> DeviceRef {
        let unit = Unit {
            volume: cfg.volume,
            source: cfg.source,
            cfg,
            powered: true,
            slot: Slot::Free,
            last_write: Instant::now(),
            woke_at: None,
            events: None,
            subscribed: vec![],
            drops_after_connect: 0,
            ignore_source_writes: 0,
            writes: vec![],
            violations: vec![],
            connects: 0,
            reads: 0,
            link_forms_at: None,
        };
        self.units().insert(id.to_string(), unit);
        DeviceRef::new(id)
    }

    pub fn transport(&self) -> SimTransport {
        SimTransport { world: self.clone() }
    }

    fn units(&self) -> MutexGuard<'_, HashMap<String, Unit>> {
        self.inner.units.lock().expect("sim lock")
    }

    fn with<R>(&self, d: &DeviceRef, f: impl FnOnce(&mut Unit) -> R) -> R {
        let mut units = self.units();
        let unit = units.get_mut(d.expose()).expect("unknown sim device");
        unit.expire_linger();
        let r = f(unit);
        drop(units);
        self.inner.changed.notify_waiters();
        r
    }

    // --- Other actors -------------------------------------------------------------------

    /// iPad (AVRCP) or app volume change: notifies (E6).
    pub fn ipad_set_volume(&self, d: &DeviceRef, v: u8) {
        self.with(d, |u| {
            u.volume = v.min(u.cfg.volume_limit);
            u.notify(Readable::Volume);
        })
    }

    /// Physical knob: changes the register silently on Gen III (E3, E6), notifies on Gen II (A0).
    pub fn knob_set_volume(&self, d: &DeviceRef, v: u8) {
        self.with(d, |u| {
            u.volume = v.min(u.cfg.volume_limit);
            if u.cfg.knob_notifies {
                u.notify(Readable::Volume);
            }
        })
    }

    /// App or physical source change: notifies. `code` as read back (Gen II: status code).
    pub fn external_set_source(&self, d: &DeviceRef, code: u8) {
        self.with(d, |u| {
            u.source = code;
            u.notify(Readable::Source);
        })
    }

    /// Another device takes the free slot (e.g. the speaker pages the iPad). False if taken.
    pub fn other_takes_slot(&self, d: &DeviceRef) -> bool {
        self.with(d, |u| {
            let free = u.slot == Slot::Free;
            if free {
                u.slot = Slot::Other;
            }
            free
        })
    }

    /// The other device lets go (e.g. the Marshall app is closed).
    pub fn other_leaves(&self, d: &DeviceRef) {
        self.with(d, |u| {
            if u.slot == Slot::Other {
                u.slot = Slot::Free;
            }
        })
    }

    pub fn set_power(&self, d: &DeviceRef, on: bool) {
        self.with(d, |u| {
            if !on {
                u.drop_pc_link();
                u.slot = Slot::Free;
            }
            u.powered = on;
        })
    }

    /// Link loss (range, interference). The speaker stays on.
    pub fn drop_link(&self, d: &DeviceRef) {
        self.with(d, |u| u.drop_pc_link())
    }

    /// The next `n` connections drop on their first operation (seen right after connect).
    pub fn drop_after_connect(&self, d: &DeviceRef, n: u32) {
        self.with(d, |u| u.drops_after_connect = n)
    }

    /// The next `n` source writes are acknowledged but change nothing.
    pub fn ignore_source_writes(&self, d: &DeviceRef, n: u32) {
        self.with(d, |u| u.ignore_source_writes = n)
    }

    // --- Observers ----------------------------------------------------------------------

    pub fn volume(&self, d: &DeviceRef) -> u8 {
        self.with(d, |u| u.volume)
    }
    pub fn source(&self, d: &DeviceRef) -> u8 {
        self.with(d, |u| u.source)
    }
    pub fn holder(&self, d: &DeviceRef) -> Holder {
        self.with(d, |u| match u.slot {
            Slot::Free => Holder::Nobody,
            Slot::Pc { .. } => Holder::Pc,
            Slot::Other => Holder::Other,
            Slot::Lingering { .. } => Holder::Lingering,
        })
    }
    pub fn is_standby(&self, d: &DeviceRef) -> bool {
        self.with(d, |u| u.powered && u.last_write.elapsed() >= u.cfg.standby_after)
    }
    /// Every write the unit received, in order.
    pub fn writes(&self, d: &DeviceRef) -> Vec<(Characteristic, Vec<u8>)> {
        self.with(d, |u| u.writes.clone())
    }
    /// Writes to anything but volume and source. Must stay empty.
    pub fn violations(&self, d: &DeviceRef) -> Vec<String> {
        self.with(d, |u| u.violations.clone())
    }
    pub fn connects(&self, d: &DeviceRef) -> u32 {
        self.with(d, |u| u.connects)
    }
    pub fn reads(&self, d: &DeviceRef) -> u32 {
        self.with(d, |u| u.reads)
    }
}

/// [`Transport`] over a [`SimWorld`].
#[derive(Debug, Clone)]
pub struct SimTransport {
    world: SimWorld,
}

impl Transport for SimTransport {
    type Link = SimLink;

    async fn connect(&self, device: &DeviceRef) -> Result<(SimLink, Events), TransportError> {
        let world = &self.world;
        let (session, delay, drop_first) = loop {
            let notified = world.inner.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let linger_until = {
                let mut units = world.units();
                let Some(u) = units.get_mut(device.expose()) else {
                    return Err(TransportError::Failed("unknown device".into()));
                };
                u.expire_linger();
                if u.powered && u.slot == Slot::Free {
                    let session = world.inner.next_session.fetch_add(1, Ordering::Relaxed);
                    u.slot = Slot::Pc { session };
                    u.link_forms_at = Some(Instant::now() + u.cfg.connect_delay);
                    u.connects += 1;
                    let drop_first = u.drops_after_connect > 0;
                    u.drops_after_connect = u.drops_after_connect.saturating_sub(1);
                    break (session, u.cfg.connect_delay, drop_first);
                }
                match u.slot {
                    Slot::Lingering { until } => Some(until),
                    _ => None,
                }
            };
            match linger_until {
                Some(until) => tokio::select! {
                    _ = sleep_until(until) => {}
                    _ = &mut notified => {}
                },
                None => notified.await,
            }
        };
        // If the caller cancels during link setup, that is a clean cancel, not a leftover handle.
        let mut link = SimLink {
            world: world.clone(),
            device: device.clone(),
            session,
            drop_first,
            closed: false,
            establishing: true,
        };
        sleep(delay).await;
        let (tx, rx) = unbounded_channel();
        let alive = world.with(device, |u| {
            let alive = u.session_alive(session);
            if alive {
                u.events = Some((session, tx));
            }
            alive
        });
        if !alive {
            return Err(TransportError::Unreachable);
        }
        link.establishing = false;
        Ok((link, rx))
    }

    /// Advertising as observed on hardware: the control identity advertises only while its
    /// slot is free (the scan stops early once heard, after ~1 s); the Fast Pair companion
    /// advertises whenever the speaker is on (~3 packets/s).
    async fn presence(&self, device: &DeviceRef, window: Duration) -> Option<Sighting> {
        let start = Instant::now();
        loop {
            let step = Duration::from_millis(250).min(window.saturating_sub(start.elapsed()));
            sleep(step).await;
            let listened = start.elapsed();
            let (control, powered) = self.world.with(device, |u| {
                let control = u.powered
                    && match u.slot {
                        Slot::Free => true,
                        Slot::Pc { .. } => u.link_forms_at.is_some_and(|t| Instant::now() < t),
                        Slot::Other | Slot::Lingering { .. } => false,
                    };
                (control, u.powered)
            });
            let companion = self.world.with(device, |u| u.cfg.companion);
            let companion = if powered && companion { (listened.as_millis() * 3 / 1000) as u32 } else { 0 };
            if (control && listened >= Duration::from_secs(1)) || listened >= window {
                return Some(Sighting { control: u32::from(control), companion, ambiguous: false, listened });
            }
        }
    }
}

/// A live simulated link. Dropping it without [`Link::close`] behaves like a leftover handle.
#[derive(Debug)]
pub struct SimLink {
    world: SimWorld,
    device: DeviceRef,
    session: u64,
    drop_first: bool,
    closed: bool,
    establishing: bool,
}

impl SimLink {
    fn guard(&mut self) -> Result<(), TransportError> {
        if std::mem::take(&mut self.drop_first) {
            self.world.drop_link(&self.device);
            return Err(TransportError::Unreachable);
        }
        let session = self.session;
        if self.world.with(&self.device, |u| u.session_alive(session)) {
            Ok(())
        } else {
            Err(TransportError::Unreachable)
        }
    }

    fn latency(&self, f: impl FnOnce(&SimConfig) -> Duration) -> Duration {
        self.world.with(&self.device, |u| f(&u.cfg))
    }

    fn release(&mut self, leftover: bool) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        let session = self.session;
        self.world.with(&self.device, |u| {
            if u.session_alive(session) {
                let linger = if leftover { u.cfg.leftover_linger } else { u.cfg.release_linger };
                u.slot = Slot::Lingering { until: Instant::now() + linger };
                u.events = None;
                u.subscribed.clear();
            }
        });
    }
}

impl Link for SimLink {
    async fn services(&mut self) -> Result<Vec<Uuid>, TransportError> {
        self.guard()?;
        let driver = self.world.with(&self.device, |u| u.cfg.driver);
        Ok(vec![Uuid::sig(0x1800), Uuid::sig(0x180a), driver.service()])
    }

    async fn read(&mut self, ch: Characteristic) -> Result<Vec<u8>, TransportError> {
        sleep(self.latency(|c| c.read_latency)).await;
        self.guard()?;
        self.world.with(&self.device, |u| {
            let reg = u
                .cfg
                .driver
                .classify(ch)
                .ok_or_else(|| TransportError::Failed("no such characteristic".into()))?;
            u.reads += 1;
            u.touch();
            Ok(u.value(reg))
        })
    }

    async fn write(&mut self, ch: Characteristic, value: Vec<u8>) -> Result<(), TransportError> {
        sleep(self.latency(|c| c.write_latency)).await;
        self.guard()?;
        self.world.with(&self.device, |u| {
            u.writes.push((ch, value.clone()));
            match (u.cfg.driver.classify(ch), value.as_slice()) {
                (Some(Readable::Volume), [v]) if *v <= u.cfg.volume_limit => {
                    u.volume = *v;
                    u.touch();
                    Ok(()) // own volume writes don't notify (E6)
                }
                (Some(Readable::Source), [code]) if u.cfg.source_codes.contains(code) => {
                    u.touch();
                    let waking = u.woke_at.is_some_and(|t| t.elapsed() < WAKING);
                    if (waking && u.cfg.standby_drops_source) || u.ignore_source_writes > 0 {
                        u.ignore_source_writes = u.ignore_source_writes.saturating_sub(1);
                        return Ok(()); // woken (or ignored), not switched
                    }
                    u.source = read_back(u.cfg.driver, *code);
                    u.notify(Readable::Source); // own source writes notify (E6)
                    Ok(())
                }
                (Some(Readable::Volume | Readable::Source), _) => {
                    Err(TransportError::Failed("value rejected".into()))
                }
                (reg, _) => {
                    u.violations.push(format!("write to {reg:?} {ch:?} {value:02x?}"));
                    Err(TransportError::Failed("write not permitted".into()))
                }
            }
        })
    }

    async fn subscribe(&mut self, ch: Characteristic) -> Result<(), TransportError> {
        self.guard()?;
        self.world.with(&self.device, |u| match u.cfg.driver.classify(ch) {
            Some(reg @ (Readable::Volume | Readable::Source)) => {
                if !u.subscribed.contains(&ch) {
                    u.subscribed.push(ch);
                }
                u.notify(reg); // subscribing pushes the current value once (E6)
                Ok(())
            }
            _ => Err(TransportError::Failed("characteristic does not notify".into())),
        })
    }

    async fn close(mut self) {
        self.release(false);
    }
}

impl Drop for SimLink {
    fn drop(&mut self) {
        self.release(!self.establishing);
    }
}
