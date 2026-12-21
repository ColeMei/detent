//! One task per speaker (ADRs 0003, 0006, 0007): the connection state machine and the
//! speaker's ordered command queue. Speakers are fully isolated from each other; the only
//! shared resource is the connect gate (one speaker in Connecting at a time).
//!
//! ```text
//! Released ──Resume/timer──▶ Waiting ──link up──▶ Connecting ──setup OK──▶ Held
//!     ▲                         ▲   ◀──3 retries fail──┘                     │
//!     └──────── Release ────────┴──────────────── link drop ◀────────────────┘
//! ```

use crate::DeviceRef;
use crate::driver::{Capabilities, Driver, Readable, Write, decode_text, gen3};
use crate::rules::{self, CapMode, Observed, Presence, VolumeIntent};
use crate::state::{SpeakerState, StateStore};
use crate::transport::{Events, Link, LinkEvent, Sighting, Transport, TransportError};
use md_protocol::{
    ErrorBody, LinkState, Origin, ReasonCode, Source, SpeakerKey, SpeakerSnapshot, VolumeChange, WaitReason,
};
use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant, sleep, sleep_until, timeout_at};
use tracing::{debug, info};

fn ms(d: Duration) -> u64 {
    d.as_millis().min(u128::from(u64::MAX)) as u64
}

pub type SpeakerResult = Result<SpeakerSnapshot, ErrorBody>;
type ReplyTx = oneshot::Sender<SpeakerResult>;

/// Static description of a managed speaker (from preferences + device bindings, ADR 0013).
#[derive(Debug, Clone)]
pub struct SpeakerConfig {
    pub key: SpeakerKey,
    /// Friendly name; defaults to the model name.
    pub name: Option<String>,
    pub device: DeviceRef,
    /// Start Released (the user's paused flag survives restarts, ADR 0006).
    pub released: bool,
    /// With `released`: resume by itself after this long (a timed release that outlived an
    /// agent restart). `None`: released until Resume.
    pub release_for: Option<Duration>,
    /// "Never go louder than" (preferences); `None`: the speaker's own maximum.
    pub limit: Option<u8>,
}

/// Settings that change while the agent runs (`set_preferences`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub name: Option<String>,
    pub limit: Option<u8>,
    pub volume_cap: u8,
}

/// Command policy (ADR 0008).
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub volume_cap: u8,
    pub deadline: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self { volume_cap: rules::DEFAULT_VOLUME_CAP, deadline: rules::COMMAND_DEADLINE }
    }
}

#[derive(Debug)]
pub(crate) enum Op {
    Status {
        refresh: bool,
    },
    Volume {
        change: VolumeChange,
        mode: CapMode,
    },
    Source(Source),
    Release {
        duration: Option<Duration>,
    },
    Resume,
    Shutdown,
    /// Applied at once in every state, never queued.
    Configure(Settings),
}

#[derive(Debug)]
pub(crate) struct Request {
    op: Op,
    deadline: Instant,
    /// When the speaker task was handed the request (queue-wait timing).
    received: Instant,
    reply: ReplyTx,
}

/// Sends requests to one speaker task.
#[derive(Debug, Clone)]
pub struct SpeakerHandle {
    pub key: SpeakerKey,
    tx: mpsc::Sender<Request>,
}

impl SpeakerHandle {
    pub(crate) async fn request(&self, op: Op, deadline: Instant) -> SpeakerResult {
        let (reply, rx) = oneshot::channel();
        let gone = || ErrorBody::new(ReasonCode::Internal, "speaker task stopped");
        self.tx.send(Request { op, deadline, received: Instant::now(), reply }).await.map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }
}

/// Starts the task for one speaker. Needs a running tokio runtime.
pub fn spawn<T: Transport>(
    transport: Arc<T>,
    cfg: SpeakerConfig,
    policy: Policy,
    store: StateStore,
    gate: Arc<Semaphore>,
) -> SpeakerHandle {
    let (tx, rx) = mpsc::channel(64);
    let start = if cfg.released { LinkState::Released } else { LinkState::Waiting };
    let mut st = SpeakerState::new(cfg.key.clone(), cfg.name.clone(), start);
    st.limit = cfg.limit;
    if cfg.released {
        st.release_until = cfg.release_for.map(|d| Instant::now() + d);
    }
    store.publish(&st);
    let task = Task {
        transport,
        device: cfg.device,
        policy,
        store,
        gate,
        rx,
        st,
        queue: VecDeque::new(),
        driver: Driver::Gen3(gen3::Layout::Modern),
        caps: Capabilities::default(),
        source_confirm: None,
        source_target: None,
        source_written: None,
        waiting_since: tokio::time::Instant::now(),
        timing: Timing::default(),
        seen: None,
        closed_at: None,
    };
    tokio::spawn(task.run(start));
    SpeakerHandle { key: cfg.key, tx }
}

// ---------------------------------------------------------------------------------------------
// Queue with merging of rapid repeats (ADR 0006 "latest wins")

/// One command inside a merged group. Each keeps its own deadline and reply.
#[derive(Debug)]
struct Member<T> {
    value: T,
    deadline: Instant,
    received: Instant,
    reply: ReplyTx,
}

#[derive(Debug)]
enum Item {
    /// Consecutive volume changes with the same cap mode. A forced command never merges with
    /// others, so one `force` can't lift the cap for them.
    Volume {
        mode: CapMode,
        members: Vec<Member<VolumeChange>>,
    },
    /// Consecutive source changes; the latest wins.
    Source {
        members: Vec<Member<Source>>,
    },
    Other(Request),
}

impl Item {
    /// The earliest deadline in the item: the group is never applied after it.
    fn deadline(&self) -> Instant {
        match self {
            Item::Volume { members, .. } => members.iter().map(|m| m.deadline).min(),
            Item::Source { members } => members.iter().map(|m| m.deadline).min(),
            Item::Other(r) => Some(r.deadline),
        }
        .expect("items are never empty")
    }

    /// When the oldest member arrived.
    fn received(&self) -> Instant {
        match self {
            Item::Volume { members, .. } => members.iter().map(|m| m.received).min(),
            Item::Source { members } => members.iter().map(|m| m.received).min(),
            Item::Other(r) => Some(r.received),
        }
        .expect("items are never empty")
    }

    fn len(&self) -> usize {
        match self {
            Item::Volume { members, .. } => members.len(),
            Item::Source { members } => members.len(),
            Item::Other(_) => 1,
        }
    }

    /// Drops members whose own deadline has passed, answering them with `err`. Returns the
    /// rest, or `None` if nothing is left.
    fn prune(self, now: Instant, err: &SpeakerResult) -> Option<Item> {
        fn split<T>(members: Vec<Member<T>>, now: Instant, err: &SpeakerResult) -> Vec<Member<T>> {
            let (expired, live): (Vec<_>, Vec<_>) = members.into_iter().partition(|m| m.deadline <= now);
            for m in expired {
                let _ = m.reply.send(err.clone());
            }
            live
        }
        match self {
            Item::Volume { mode, members } => {
                let members = split(members, now, err);
                (!members.is_empty()).then_some(Item::Volume { mode, members })
            }
            Item::Source { members } => {
                let members = split(members, now, err);
                (!members.is_empty()).then_some(Item::Source { members })
            }
            Item::Other(r) if r.deadline <= now && matches!(r.op, Op::Status { refresh: true }) => {
                let _ = r.reply.send(err.clone());
                None
            }
            other => Some(other),
        }
    }

    fn reply(self, result: &SpeakerResult) {
        match self {
            Item::Volume { members, .. } => {
                members.into_iter().for_each(|m| drop(m.reply.send(result.clone())))
            }
            Item::Source { members } => members.into_iter().for_each(|m| drop(m.reply.send(result.clone()))),
            Item::Other(r) => drop(r.reply.send(result.clone())),
        }
    }
}

/// The merged effect of a volume group, in arrival order (`set` replaces, `by` adds up).
fn merged_intent(members: &[Member<VolumeChange>]) -> VolumeIntent {
    let (first, rest) = members.split_first().expect("items are never empty");
    rest.iter().fold(first.value.into(), |intent, m| rules::merge(intent, m.value))
}

/// Appends a request; consecutive volume (same cap mode) or source changes merge into one
/// group. Members keep their own deadlines; the group runs before the earliest of them.
fn push(queue: &mut VecDeque<Item>, req: Request) {
    let Request { op, deadline, received, reply } = req;
    match (op, queue.back_mut()) {
        (Op::Volume { change, mode }, Some(Item::Volume { mode: m, members })) if *m == mode => {
            members.push(Member { value: change, deadline, received, reply });
        }
        (Op::Source(s), Some(Item::Source { members })) => {
            members.push(Member { value: s, deadline, received, reply })
        }
        (Op::Volume { change, mode }, _) => queue.push_back(Item::Volume {
            mode,
            members: vec![Member { value: change, deadline, received, reply }],
        }),
        (Op::Source(s), _) => {
            queue.push_back(Item::Source { members: vec![Member { value: s, deadline, received, reply }] })
        }
        (op, _) => queue.push_back(Item::Other(Request { op, deadline, received, reply })),
    }
}

// ---------------------------------------------------------------------------------------------
// Link setup (Connecting): discover, subscribe, read. Never writes: a write wakes a sleeping
// speaker (ADR 0006).

#[derive(Debug)]
struct Setup {
    driver: Driver,
    caps: Capabilities,
    volume: u8,
    source: Option<Source>,
    model: Option<String>,
    firmware: Option<String>,
}

fn decode_err(e: crate::driver::DriverError) -> TransportError {
    TransportError::Failed(e.to_string())
}

async fn setup<L: Link>(link: &mut L, events: &mut Events) -> Result<Setup, TransportError> {
    let driver = Driver::detect(&link.services().await?)
        .ok_or_else(|| TransportError::Failed("no known control service".into()))?;
    // Subscribe before reading so no change is missed between the two.
    for ch in driver.notifying() {
        link.subscribe(ch).await?;
    }
    // Subscribing echoes each current value once. The reads below are newer, so drop the
    // echoes; applying them later could overwrite a newer read (e.g. after a silent knob turn).
    while let Ok(ev) = events.try_recv() {
        if ev == LinkEvent::Dropped {
            return Err(TransportError::Unreachable);
        }
    }
    let reg = |r: Readable| driver.characteristic(r).expect("every driver has this register");
    let text = |b: Result<Vec<u8>, TransportError>| b.ok().map(|b| decode_text(&b)).filter(|s| !s.is_empty());
    // Model from the Device Information service, else the OS device name (`WOBURN III [LE]`).
    let model = text(link.read(reg(Readable::Model)).await).or_else(|| link.device_name());
    let firmware = text(link.read(reg(Readable::Firmware)).await);
    // Gen III reports its range in the volume limit register; Gen II has none (range per model).
    let limit = match driver.characteristic(Readable::VolumeLimit) {
        Some(ch) => Some(gen3::decode_limit(&link.read(ch).await?).map_err(decode_err)?),
        None => None,
    };
    let source = driver.decode_source(&link.read(reg(Readable::Source)).await?).map_err(decode_err)?;
    let caps = driver.capabilities(model.as_deref(), limit, source.supported);
    let volume = driver
        .decode_volume(&link.read(reg(Readable::Volume)).await?, caps.volume_max)
        .map_err(decode_err)?;
    Ok(Setup { driver, caps, volume, source: source.current, model, firmware })
}

#[derive(Debug)]
enum Progress {
    Connecting,
    Waiting,
}

/// The standing connection request plus setup, with silent retries and backoff. Never fails:
/// it resolves once the speaker is ready. Cancelled by dropping it.
async fn establish<T: Transport>(
    transport: Arc<T>,
    device: DeviceRef,
    gate: Arc<Semaphore>,
    progress: mpsc::UnboundedSender<Progress>,
) -> (T::Link, Events, Setup) {
    let mut attempt = 0;
    let mut failures = 0;
    loop {
        match transport.connect(&device).await {
            Err(e) => debug!("connect failed: {e}"),
            Ok((mut link, mut events)) => {
                let _permit = gate.acquire().await.expect("connect gate is never closed");
                let _ = progress.send(Progress::Connecting);
                match setup(&mut link, &mut events).await {
                    Ok(s) => return (link, events, s),
                    Err(e) => {
                        debug!("setup failed: {e}");
                        link.close().await;
                        failures += 1;
                        if failures <= rules::SETUP_RETRIES {
                            continue; // silent retry, no backoff (drop right after connect)
                        }
                        failures = 0;
                        let _ = progress.send(Progress::Waiting);
                    }
                }
            }
        }
        sleep(rules::backoff(attempt)).await;
        attempt += 1;
    }
}

/// The presence scan running while Waiting (its result arrives as a state change).
#[derive(Default)]
struct Scan {
    task: Option<JoinHandle<Option<Sighting>>>,
}

async fn join_opt<R>(h: &mut Option<JoinHandle<R>>) -> Option<R> {
    match h {
        Some(h) => h.await.ok(),
        None => std::future::pending().await,
    }
}

async fn sleep_until_opt(t: Option<Instant>) {
    match t {
        Some(t) => sleep_until(t).await,
        None => std::future::pending().await,
    }
}

// ---------------------------------------------------------------------------------------------
// The task

enum Next<L> {
    Released,
    Waiting,
    Held(L, Events, Setup),
    Exit,
}

/// How executing one queued item ended.
enum Flow {
    Continue,
    /// The link is gone; back to Waiting.
    Lost,
    Release(Option<Duration>, ReplyTx),
    Exit(ReplyTx),
}

struct Failure {
    body: ErrorBody,
    lost: bool,
}

impl Failure {
    fn new(code: ReasonCode, msg: impl Into<String>) -> Self {
        Self { body: ErrorBody::new(code, msg), lost: false }
    }
}

impl From<ErrorBody> for Failure {
    fn from(body: ErrorBody) -> Self {
        Self { body, lost: false }
    }
}

impl From<TransportError> for Failure {
    fn from(e: TransportError) -> Self {
        match e {
            TransportError::Unreachable => Self {
                body: ErrorBody::new(ReasonCode::Unreachable, "the link to the speaker dropped"),
                lost: true,
            },
            TransportError::Failed(m) => {
                Self::new(ReasonCode::Unreachable, format!("the speaker rejected the operation: {m}"))
            }
        }
    }
}

fn timeout_failure() -> Failure {
    Failure::new(ReasonCode::Timeout, "the speaker didn't respond before the deadline")
}

const IN_USE_HINT: &str = "not connected before the deadline: probably in use by another device (the \
                           speaker was heard clearly for 15 s, but never offered its control connection). Close \
                           the Marshall app, switch the speaker's source, or turn off the other device's \
                           Bluetooth";

/// Where one command's time went (logged per command; ADR 0010 diagnostic log).
#[derive(Debug, Default)]
struct Timing {
    reads: u32,
    read: Duration,
    write: Option<Duration>,
}

#[derive(Debug, Clone, Copy)]
enum Io {
    Read,
    Write,
}

struct Task<T: Transport> {
    transport: Arc<T>,
    device: DeviceRef,
    policy: Policy,
    store: StateStore,
    gate: Arc<Semaphore>,
    rx: mpsc::Receiver<Request>,
    st: SpeakerState,
    queue: VecDeque<Item>,
    driver: Driver,
    caps: Capabilities,
    source_confirm: Option<Instant>,
    /// The source being switched to and how many writes were sent for it. A Woburn III in
    /// standby wakes on the first write but drops it (2026-12-21); one resend switches it.
    source_target: Option<(Source, u8)>,
    /// When the last source write was acknowledged (confirmation timing).
    source_written: Option<Instant>,
    /// When the current Waiting period began (connect timing).
    waiting_since: Instant,
    timing: Timing,
    /// Last presence diagnosis while Waiting, reused for [`rules::PRESENCE_FRESH`].
    seen: Option<(Instant, Presence)>,
    /// When we last closed our own link (its slot stays held ~4.5 s).
    closed_at: Option<Instant>,
}

impl<T: Transport> Task<T> {
    async fn run(mut self, start: LinkState) {
        let mut next = if start == LinkState::Released { Next::Released } else { Next::Waiting };
        loop {
            next = match next {
                Next::Released => self.released().await,
                Next::Waiting => self.waiting().await,
                Next::Held(link, events, setup) => self.held(link, events, setup).await,
                Next::Exit => break,
            };
        }
        self.fail_queue(ReasonCode::Internal, "the agent is shutting down");
        debug!(speaker = %self.st.key, "speaker task stopped");
    }

    // --- helpers --------------------------------------------------------------------------

    fn publish(&self) -> SpeakerSnapshot {
        self.store.publish(&self.st)
    }

    fn snapshot(&self) -> SpeakerResult {
        Ok(self.st.render(Instant::now()))
    }

    fn set_link(&mut self, state: LinkState, reason: Option<WaitReason>) {
        if self.st.link != state || self.st.reason != reason {
            if self.st.link != state {
                info!(speaker = %self.st.key, from = ?self.st.link, to = ?state, "link state");
            }
            self.st.link = state;
            self.st.reason = reason;
            self.st.since = Instant::now();
            self.publish();
        }
    }

    fn enter_released(&mut self, duration: Option<Duration>) {
        self.st.release_until = duration.map(|d| Instant::now() + d);
        self.fail_queue(ReasonCode::Released, "released by the user");
        self.source_confirm = None;
        self.source_target = None;
        self.set_link(LinkState::Released, None);
        self.publish(); // release_until may change while already released
    }

    fn fail_queue(&mut self, code: ReasonCode, msg: &str) {
        let err = Err(ErrorBody::new(code, msg));
        for item in self.queue.drain(..) {
            item.reply(&err);
        }
    }

    /// Answers every queued command whose own deadline has passed (Waiting / Connecting).
    fn expire(&mut self, now: Instant) {
        if self.st.reason == Some(WaitReason::InUse) {
            let err = Err(ErrorBody::new(ReasonCode::InUse, IN_USE_HINT));
            let queue = std::mem::take(&mut self.queue);
            self.queue = queue.into_iter().filter_map(|i| i.prune(now, &err)).collect();
            return;
        }
        let msg = match self.st.reason {
            Some(WaitReason::NotSeen) => {
                "not connected before the deadline: the speaker wasn't seen (it may be off, out of range \
                 or in use by another device)"
            }
            Some(WaitReason::Retrying) => {
                "not connected before the deadline: the speaker was found, but setting up control kept failing"
            }
            _ => "not connected before the deadline",
        };
        let err = Err(ErrorBody::new(ReasonCode::Unreachable, msg));
        let queue = std::mem::take(&mut self.queue);
        self.queue = queue.into_iter().filter_map(|i| i.prune(now, &err)).collect();
    }

    fn earliest_deadline(&self) -> Option<Instant> {
        self.queue.iter().map(Item::deadline).min()
    }

    /// The last diagnosis, if recent enough to act on.
    fn fresh_presence(&self) -> Option<Presence> {
        self.seen.filter(|(at, _)| at.elapsed() <= rules::PRESENCE_FRESH).map(|(_, p)| p)
    }

    /// Starts a background advert scan unless one is running. On demand only: no polling.
    fn start_scan(&self, scan: &mut Scan) {
        if scan.task.is_none() {
            let (transport, device) = (self.transport.clone(), self.device.clone());
            scan.task =
                Some(tokio::spawn(async move { transport.presence(&device, rules::PRESENCE_SCAN).await }));
        }
    }

    /// Applies a diagnosis: shown in the snapshot only. Queued commands keep waiting for their
    /// deadline whatever it says (ADR 0014); at the deadline `in_use` names the likely cause.
    fn on_presence(&mut self, p: Presence) {
        self.seen = Some((Instant::now(), p));
        if self.st.link != LinkState::Waiting {
            return; // already connecting: the slot was free after all
        }
        debug!(speaker = %self.st.key, presence = ?p, "presence");
        let reason = match p {
            Presence::InUse => Some(WaitReason::InUse),
            Presence::NotSeen => Some(WaitReason::NotSeen),
            Presence::Available | Presence::Unknown => self.st.reason.filter(|r| *r == WaitReason::Retrying),
        };
        self.set_link(LinkState::Waiting, reason);
    }

    // --- Released -------------------------------------------------------------------------

    async fn released(&mut self) -> Next<T::Link> {
        if self.st.link != LinkState::Released {
            self.enter_released(None);
        }
        loop {
            tokio::select! {
                req = self.rx.recv() => {
                    let Some(Request { op, reply, .. }) = req else { return Next::Exit };
                    match op {
                        Op::Status { .. } => { let _ = reply.send(self.snapshot()); }
                        Op::Release { duration } => {
                            self.enter_released(duration);
                            let _ = reply.send(self.snapshot());
                        }
                        Op::Resume => {
                            self.st.release_until = None;
                            self.set_link(LinkState::Waiting, None);
                            let _ = reply.send(self.snapshot());
                            return Next::Waiting;
                        }
                        Op::Shutdown => { let _ = reply.send(self.snapshot()); return Next::Exit; }
                        Op::Configure(c) => { self.configure(c); let _ = reply.send(self.snapshot()); }
                        Op::Volume { .. } | Op::Source(_) => {
                            let _ = reply.send(Err(ErrorBody::new(
                                ReasonCode::Released,
                                "control was released: resume first (detent resume)",
                            )));
                        }
                    }
                }
                _ = sleep_until_opt(self.st.release_until) => {
                    info!(speaker = %self.st.key, "timed release expired");
                    self.st.release_until = None;
                    self.set_link(LinkState::Waiting, None);
                    return Next::Waiting;
                }
            }
        }
    }

    // --- Waiting / Connecting -------------------------------------------------------------

    async fn waiting(&mut self) -> Next<T::Link> {
        self.set_link(LinkState::Waiting, None);
        self.waiting_since = Instant::now();
        self.seen = None;
        let (ptx, mut prx) = mpsc::unbounded_channel();
        let fut = establish(self.transport.clone(), self.device.clone(), self.gate.clone(), ptx);
        tokio::pin!(fut);
        let mut scan = Scan::default();
        let next = loop {
            let deadline = self.earliest_deadline();
            tokio::select! {
                (link, events, setup) = &mut fut => break Next::Held(link, events, setup),
                Some(p) = prx.recv() => match p {
                    Progress::Connecting => self.set_link(LinkState::Connecting, None),
                    Progress::Waiting => self.set_link(LinkState::Waiting, Some(WaitReason::Retrying)),
                },
                r = join_opt(&mut scan.task) => {
                    scan.task = None;
                    let settling = self.closed_at.is_some_and(|t| t.elapsed() < rules::SLOT_SETTLE);
                    self.on_presence(rules::diagnose(r.flatten(), settling));
                }
                req = self.rx.recv() => {
                    let Some(req) = req else { break Next::Exit };
                    if let Some(next) = self.waiting_request(req, &mut scan) {
                        break next;
                    }
                }
                _ = sleep_until_opt(deadline) => self.expire(Instant::now()),
            }
        };
        if let Some(task) = scan.task.take() {
            task.abort();
        }
        next
    }

    fn waiting_request(&mut self, req: Request, scan: &mut Scan) -> Option<Next<T::Link>> {
        match req.op {
            // A refresh while Waiting answers at once and starts a scan (unless a recent
            // diagnosis exists); the reason follows as a `speaker` event when it ends.
            Op::Status { refresh } => {
                if refresh && self.st.link == LinkState::Waiting && self.fresh_presence().is_none() {
                    self.start_scan(scan);
                }
                let _ = req.reply.send(self.snapshot());
            }
            Op::Resume => {
                let _ = req.reply.send(self.snapshot());
            }
            Op::Release { duration } => {
                self.enter_released(duration);
                let _ = req.reply.send(self.snapshot());
                return Some(Next::Released);
            }
            Op::Shutdown => {
                let _ = req.reply.send(self.snapshot());
                return Some(Next::Exit);
            }
            Op::Configure(c) => {
                self.configure(c);
                let _ = req.reply.send(self.snapshot());
            }
            // Never rejected early: the slot may free at any moment and the standing connection
            // request would take it (ADR 0014).
            Op::Volume { .. } | Op::Source(_) => {
                push(&mut self.queue, req);
                if self.st.link == LinkState::Waiting && self.fresh_presence().is_none() {
                    self.start_scan(scan);
                }
            }
        }
        None
    }

    // --- Held -----------------------------------------------------------------------------

    async fn held(&mut self, mut link: T::Link, mut events: Events, setup: Setup) -> Next<T::Link> {
        let now = Instant::now();
        self.driver = setup.driver;
        self.st.model = setup.model;
        self.st.firmware = setup.firmware;
        self.st.volume_max = setup.caps.volume_max;
        self.st.sources = setup.caps.sources.clone();
        self.caps = setup.caps;
        self.st.volume = Some(Observed::new(setup.volume, Origin::Read, now));
        self.st.source = setup.source.map(|s| Observed::new(s, Origin::Read, now));
        self.st.reason = None;
        self.st.link = LinkState::Held;
        self.st.since = now;
        info!(speaker = %self.st.key, driver = self.driver.name(), connect_ms = ms(now - self.waiting_since), "link held");
        self.publish();

        loop {
            while let Some(item) = self.queue.pop_front() {
                match self.execute(&mut link, item).await {
                    Flow::Continue => {}
                    Flow::Lost => return self.lose(link).await,
                    Flow::Release(duration, reply) => {
                        link.close().await;
                        self.closed_at = Some(Instant::now());
                        self.enter_released(duration);
                        let _ = reply.send(self.snapshot());
                        return Next::Released;
                    }
                    Flow::Exit(reply) => {
                        link.close().await;
                        self.set_link(LinkState::Released, None);
                        let _ = reply.send(self.snapshot());
                        return Next::Exit;
                    }
                }
            }
            tokio::select! {
                ev = events.recv() => match ev {
                    Some(LinkEvent::Notification { characteristic, value }) => self.on_notification(characteristic, &value),
                    Some(LinkEvent::Dropped) | None => return self.lose(link).await,
                },
                req = self.rx.recv() => {
                    let Some(req) = req else {
                        link.close().await;
                        return Next::Exit;
                    };
                    self.accept(req);
                    while let Ok(req) = self.rx.try_recv() {
                        self.accept(req);
                    }
                }
                _ = sleep_until_opt(self.source_confirm) => {
                    self.source_confirm = None;
                    if let Err(f) = self.confirm_source(&mut link).await && f.lost {
                        return self.lose(link).await;
                    }
                }
            }
        }
    }

    /// Queues a request while Held; settings apply at once.
    fn accept(&mut self, req: Request) {
        match req.op {
            Op::Configure(c) => {
                self.configure(c);
                let _ = req.reply.send(self.snapshot());
            }
            _ => push(&mut self.queue, req),
        }
    }

    /// New name, limit or cap. A lower limit never moves the speaker: it applies from the next
    /// change (design spec § 11).
    fn configure(&mut self, c: Settings) {
        self.policy.volume_cap = c.volume_cap;
        self.st.name = c.name;
        self.st.limit = c.limit;
        self.publish();
    }

    async fn lose(&mut self, link: T::Link) -> Next<T::Link> {
        info!(speaker = %self.st.key, "link dropped");
        link.close().await;
        self.closed_at = Some(Instant::now());
        self.source_confirm = None;
        self.source_target = None;
        if let Some(s) = self.st.source.as_mut() {
            s.pending = false;
        }
        Next::Waiting
    }

    async fn execute(&mut self, link: &mut T::Link, item: Item) -> Flow {
        // Commands that waited past their own deadline (e.g. behind a slow operation) are
        // answered and left out; the rest run before the earliest remaining deadline.
        let late = Err(timeout_failure().body);
        let Some(item) = item.prune(Instant::now(), &late) else { return Flow::Continue };
        self.timing = Timing::default();
        let (started, received, merged) = (Instant::now(), item.received(), item.len());
        let result = match &item {
            Item::Volume { mode, members } => {
                self.set_volume(link, merged_intent(members), *mode, item.deadline()).await
            }
            Item::Source { members } => {
                let latest = members.last().expect("items are never empty").value;
                self.set_source(link, latest, item.deadline()).await
            }
            Item::Other(_) => {
                let Item::Other(Request { op, deadline, reply, .. }) = item else { unreachable!() };
                return match op {
                    Op::Status { refresh: true } => match self.refresh(link, deadline).await {
                        Ok(()) => {
                            let _ = reply.send(self.snapshot());
                            Flow::Continue
                        }
                        Err(f) => {
                            let lost = f.lost;
                            let _ = reply.send(Err(f.body));
                            if lost { Flow::Lost } else { Flow::Continue }
                        }
                    },
                    Op::Status { refresh: false } | Op::Resume => {
                        let _ = reply.send(self.snapshot());
                        Flow::Continue
                    }
                    Op::Release { duration } => Flow::Release(duration, reply),
                    Op::Shutdown => Flow::Exit(reply),
                    Op::Configure(c) => {
                        self.configure(c);
                        let _ = reply.send(self.snapshot());
                        Flow::Continue
                    }
                    Op::Volume { .. } | Op::Source(_) => unreachable!("queued as merged items"),
                };
            }
        };
        let t = std::mem::take(&mut self.timing);
        info!(
            speaker = %self.st.key,
            op = if matches!(item, Item::Volume { .. }) { "volume" } else { "source" },
            merged,
            queued_ms = ms(started - received),
            reads = t.reads,
            read_ms = ms(t.read),
            write_ms = t.write.map(ms),
            total_ms = ms(received.elapsed()),
            outcome = result.as_ref().err().map_or("ok", |f| f.body.code.name()),
            "command timing"
        );
        let lost = matches!(&result, Err(f) if f.lost);
        item.reply(&result.map_err(|f| f.body));
        if lost { Flow::Lost } else { Flow::Continue }
    }

    async fn io<R>(
        &mut self,
        kind: Io,
        deadline: Instant,
        op: impl Future<Output = Result<R, TransportError>>,
    ) -> Result<R, Failure> {
        let t0 = Instant::now();
        let r = match timeout_at(deadline, op).await {
            Ok(r) => r.map_err(Failure::from),
            Err(_) => Err(timeout_failure()),
        };
        match kind {
            Io::Read => {
                self.timing.reads += 1;
                self.timing.read += t0.elapsed();
            }
            Io::Write => self.timing.write = Some(t0.elapsed()),
        }
        r
    }

    async fn read_volume(&mut self, link: &mut T::Link, deadline: Instant) -> Result<u8, Failure> {
        let ch = self.driver.characteristic(Readable::Volume).expect("every driver has a volume");
        let bytes = self.io(Io::Read, deadline, link.read(ch)).await?;
        let v = self
            .driver
            .decode_volume(&bytes, self.caps.volume_max)
            .map_err(|e| Failure::new(ReasonCode::Internal, e.to_string()))?;
        self.st.volume = Some(Observed::new(v, Origin::Read, Instant::now()));
        Ok(v)
    }

    async fn read_source(
        &mut self,
        link: &mut T::Link,
        deadline: Instant,
    ) -> Result<Option<Source>, Failure> {
        let ch = self.driver.characteristic(Readable::Source).expect("every driver has a source");
        let bytes = self.io(Io::Read, deadline, link.read(ch)).await?;
        let r = self
            .driver
            .decode_source(&bytes)
            .map_err(|e| Failure::new(ReasonCode::Internal, e.to_string()))?;
        if let Some(s) = r.current {
            self.st.source = Some(Observed::new(s, Origin::Read, Instant::now()));
        }
        Ok(r.current)
    }

    /// Reads volume and source (flyout open, CLI status). A read wakes a Woburn III from standby
    /// (corrected 2026-12-21); a source write right after it may be dropped and is resent.
    async fn refresh(&mut self, link: &mut T::Link, deadline: Instant) -> Result<(), Failure> {
        let r = async {
            self.read_volume(link, deadline).await?;
            self.read_source(link, deadline).await?;
            Ok(())
        }
        .await;
        self.publish();
        r
    }

    async fn set_volume(
        &mut self,
        link: &mut T::Link,
        intent: VolumeIntent,
        mode: CapMode,
        deadline: Instant,
    ) -> Result<SpeakerSnapshot, Failure> {
        if Instant::now() >= deadline {
            return Err(timeout_failure()); // never apply after the deadline
        }
        let max = match (self.caps.volume_write, self.caps.volume_max) {
            (true, Some(max)) => max,
            _ => {
                return Err(Failure::new(
                    ReasonCode::Unsupported,
                    "volume control is not verified on this speaker",
                ));
            }
        };
        let current = match &self.st.volume {
            Some(v) if v.is_fresh(Instant::now()) => v.value,
            _ => {
                let v = self.read_volume(link, deadline).await?;
                self.publish();
                v
            }
        };
        let target = rules::limit(current, rules::resolve(current, intent, max)?, self.st.limit);
        let target = rules::cap(current, target, self.policy.volume_cap, mode)?;
        if target == current {
            return Ok(self.publish()); // nothing to write; don't wake the speaker
        }
        let (ch, bytes) = self
            .driver
            .encode_write(&self.caps, Write::Volume(target))
            .map_err(|e| Failure::new(ReasonCode::Unsupported, e.to_string()))?;
        let before = self.st.volume.clone();
        self.st.volume =
            Some(Observed { pending: true, ..Observed::new(target, Origin::OwnWrite, Instant::now()) });
        self.publish();
        match self.io(Io::Write, deadline, link.write(ch, bytes)).await {
            Ok(()) => {
                // Confirmed by the write response (ADR 0008).
                self.st.volume = Some(Observed::new(target, Origin::OwnWrite, Instant::now()));
                Ok(self.publish())
            }
            Err(f) => {
                // Revert, and treat the old value as stale: the write may or may not have landed.
                self.st.volume = before.map(|mut b| {
                    b.at = Instant::now().checked_sub(rules::FRESH_FOR * 2).unwrap_or(b.at);
                    b
                });
                self.publish();
                let msg = format!("{}; volume change to {target} reverted", f.body.message);
                self.store.error(&self.st.key, ErrorBody::new(f.body.code, msg));
                Err(f)
            }
        }
    }

    async fn set_source(
        &mut self,
        link: &mut T::Link,
        source: Source,
        deadline: Instant,
    ) -> Result<SpeakerSnapshot, Failure> {
        if Instant::now() >= deadline {
            return Err(timeout_failure());
        }
        if !self.caps.sources.contains(&source) {
            let verified: Vec<_> = self.caps.sources.iter().map(|s| s.name()).collect();
            let msg = if verified.is_empty() {
                format!("{} is not verified on this speaker (no sources verified)", source.name())
            } else {
                format!(
                    "{} is not verified on this speaker (verified: {})",
                    source.name(),
                    verified.join(", ")
                )
            };
            return Err(Failure::new(ReasonCode::Unsupported, msg));
        }
        if matches!(&self.st.source, Some(s) if s.value == source && !s.pending) {
            return Ok(self.publish());
        }
        let (ch, bytes) = self
            .driver
            .encode_write(&self.caps, Write::Source(source))
            .map_err(|e| Failure::new(ReasonCode::Unsupported, e.to_string()))?;
        let before = self.st.source.clone();
        self.st.source =
            Some(Observed { pending: true, ..Observed::new(source, Origin::OwnWrite, Instant::now()) });
        self.publish();
        match self.io(Io::Write, deadline, link.write(ch, bytes)).await {
            Ok(()) => {
                // Confirmed by its notification, or by a read-back if none arrives.
                self.source_written = Some(Instant::now());
                self.source_confirm = Some(Instant::now() + rules::SOURCE_CONFIRM);
                self.source_target = Some((source, 1));
                Ok(self.publish())
            }
            Err(f) => {
                self.st.source = before;
                self.publish();
                let msg = format!("{}; source change to {} reverted", f.body.message, source.name());
                self.store.error(&self.st.key, ErrorBody::new(f.body.code, msg));
                Err(f)
            }
        }
    }

    /// No notification confirmed the source write in time: read it back. Still the old source
    /// (a speaker in standby drops the write that wakes it): send it once more, then give up
    /// with an error so nobody waits for a switch that won't come.
    async fn confirm_source(&mut self, link: &mut T::Link) -> Result<(), Failure> {
        let Some((target, writes)) = self.source_target.take() else {
            return Ok(());
        };
        let deadline = Instant::now() + self.policy.deadline;
        let result = self.read_source(link, deadline).await;
        let matched = matches!(&result, Ok(a) if *a == Some(target));
        info!(
            speaker = %self.st.key,
            confirmed_by = "read_back",
            confirm_ms = self.source_written.map(|t| ms(t.elapsed())),
            matched,
            writes,
            "source confirmation"
        );
        if result.is_ok() && !matched && writes < rules::SOURCE_WRITES {
            let (ch, bytes) = self
                .driver
                .encode_write(&self.caps, Write::Source(target))
                .map_err(|e| Failure::new(ReasonCode::Unsupported, e.to_string()))?;
            self.st.source =
                Some(Observed { pending: true, ..Observed::new(target, Origin::OwnWrite, Instant::now()) });
            self.publish();
            if let Err(f) = self.io(Io::Write, deadline, link.write(ch, bytes)).await {
                self.source_failed(target, &f.body.message);
                return Err(f);
            }
            self.source_target = Some((target, writes + 1));
            self.source_confirm = Some(Instant::now() + rules::SOURCE_CONFIRM);
            return Ok(());
        }
        self.source_written = None;
        if result.is_ok() && !matched {
            self.source_failed(target, "the speaker stayed on its input");
        }
        if let Some(s) = self.st.source.as_mut() {
            s.pending = false;
        }
        self.publish();
        result.map(|_| ())
    }

    /// The switch to `target` didn't happen: say so; the state shows the speaker's own input.
    fn source_failed(&mut self, target: Source, why: &str) {
        if let Some(s) = self.st.source.as_mut() {
            s.pending = false;
        }
        let msg = format!("source change to {} was not confirmed by the speaker ({why})", target.name());
        self.store.error(&self.st.key, ErrorBody::new(ReasonCode::Unreachable, msg));
        self.publish();
    }

    fn on_notification(&mut self, ch: crate::Characteristic, value: &[u8]) {
        let now = Instant::now();
        match self.driver.classify(ch) {
            Some(Readable::Volume) => match self.driver.decode_volume(value, self.caps.volume_max) {
                // A notification while our own write is pending is the subscribe echo or an
                // external change; either way it is the speaker's truth.
                Ok(v) => self.st.volume = Some(Observed::new(v, Origin::Notification, now)),
                Err(e) => debug!("ignored volume notification: {e}"),
            },
            Some(Readable::Source) => match self.driver.decode_source(value) {
                Ok(r) => {
                    if let Some(s) = r.current {
                        match self.source_target {
                            Some((target, _)) if target == s => {
                                self.source_confirm = None;
                                self.source_target = None;
                                info!(
                                    speaker = %self.st.key,
                                    confirmed_by = "notification",
                                    confirm_ms = self.source_written.take().map(|t| ms(t.elapsed())),
                                    "source confirmation"
                                );
                            }
                            // Still switching: the old input reported again; the read-back
                            // decides (and resends if needed).
                            Some(_) => {
                                debug!(speaker = %self.st.key, "source notification while switching ignored");
                                return;
                            }
                            None => {}
                        }
                        self.st.source = Some(Observed::new(s, Origin::Notification, now));
                    }
                }
                Err(e) => debug!("ignored source notification: {e}"),
            },
            _ => return,
        }
        self.publish();
    }
}
