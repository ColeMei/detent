//! State store (ADR 0005 rule 3, ADR 0008): the single source of truth for every client.

use crate::rules::Observed;
use md_protocol::{
    ErrorBody, Event, Link, LinkState, Source, SpeakerKey, SpeakerSnapshot, Value, WaitReason,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio::time::Instant;

/// Internal per-speaker state with real instants; rendered to a wire snapshot on demand.
#[derive(Debug, Clone)]
pub struct SpeakerState {
    pub key: SpeakerKey,
    pub name: Option<String>,
    pub model: Option<String>,
    pub firmware: Option<String>,
    pub link: LinkState,
    pub reason: Option<WaitReason>,
    pub since: Instant,
    pub release_until: Option<Instant>,
    pub volume: Option<Observed<u8>>,
    pub volume_max: Option<u8>,
    /// "Never go louder than" (preferences).
    pub limit: Option<u8>,
    pub source: Option<Observed<Source>>,
    pub sources: Vec<Source>,
}

impl SpeakerState {
    pub fn new(key: SpeakerKey, name: Option<String>, link: LinkState) -> Self {
        Self {
            key,
            name,
            model: None,
            firmware: None,
            link,
            reason: None,
            since: Instant::now(),
            release_until: None,
            volume: None,
            volume_max: None,
            limit: None,
            source: None,
            sources: vec![],
        }
    }

    pub fn render(&self, now: Instant) -> SpeakerSnapshot {
        let live = self.link == LinkState::Held;
        fn value<T: Clone>(o: &Observed<T>, now: Instant, live: bool) -> Value<T> {
            Value {
                value: o.value.clone(),
                origin: o.origin,
                age_ms: ms(now.saturating_duration_since(o.at)),
                pending: o.pending,
                live,
            }
        }
        SpeakerSnapshot {
            key: self.key.clone(),
            name: self.name.clone().or_else(|| self.model.clone()).unwrap_or_else(|| self.key.to_string()),
            model: self.model.clone(),
            firmware: self.firmware.clone(),
            link: Link {
                state: self.link,
                reason: self.reason,
                since_ms: ms(now.saturating_duration_since(self.since)),
                resume_in_secs: self
                    .release_until
                    .filter(|_| self.link == LinkState::Released)
                    .map(|t| t.saturating_duration_since(now).as_secs_f64().ceil() as u64),
            },
            volume: self.volume.as_ref().map(|o| value(o, now, live)),
            volume_max: self.volume_max,
            volume_limit: self.limit,
            source: self.source.as_ref().map(|o| value(o, now, live)),
            sources: self.sources.clone(),
        }
    }
}

impl SpeakerState {
    /// Equal for clients: everything except when values were observed and when the link
    /// state was entered (both only feed the timing fields of a snapshot).
    fn same_content(&self, other: &Self) -> bool {
        fn same<T: PartialEq>(a: &Option<Observed<T>>, b: &Option<Observed<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => a.value == b.value && a.origin == b.origin && a.pending == b.pending,
                (None, None) => true,
                _ => false,
            }
        }
        self.key == other.key
            && self.name == other.name
            && self.model == other.model
            && self.firmware == other.firmware
            && self.link == other.link
            && self.reason == other.reason
            && self.release_until == other.release_until
            && same(&self.volume, &other.volume)
            && self.volume_max == other.volume_max
            && self.limit == other.limit
            && same(&self.source, &other.source)
            && self.sources == other.sources
    }
}

fn ms(d: std::time::Duration) -> u64 {
    d.as_millis().min(u128::from(u64::MAX)) as u64
}

/// Latest state of every speaker plus the event stream clients `watch`.
#[derive(Debug, Clone)]
pub struct StateStore {
    speakers: Arc<Mutex<BTreeMap<SpeakerKey, SpeakerState>>>,
    events: broadcast::Sender<Event>,
}

impl Default for StateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl StateStore {
    pub fn new() -> Self {
        Self { speakers: Arc::default(), events: broadcast::channel(256).0 }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn snapshot(&self, key: &SpeakerKey) -> Option<SpeakerSnapshot> {
        let now = Instant::now();
        self.lock().get(key).map(|s| s.render(now))
    }

    pub fn all(&self) -> Vec<SpeakerSnapshot> {
        let now = Instant::now();
        self.lock().values().map(|s| s.render(now)).collect()
    }

    /// Stores the state and sends a `speaker` event only if its content changed. Timing fields
    /// (value ages, `since_ms`) never count as a change on their own, so a read that confirms
    /// the same value, or a second publish of the same state, stays silent (protocol § Events).
    pub(crate) fn publish(&self, state: &SpeakerState) -> SpeakerSnapshot {
        let snapshot = state.render(Instant::now());
        let changed = {
            let mut map = self.lock();
            let changed = map.get(&state.key).is_none_or(|old| !old.same_content(state));
            map.insert(state.key.clone(), state.clone());
            changed
        };
        if changed {
            let _ = self.events.send(Event::Speaker { speaker: snapshot.clone() });
        }
        snapshot
    }

    /// Drops a forgotten speaker and tells the watchers.
    pub(crate) fn remove(&self, key: &SpeakerKey) {
        if self.lock().remove(key).is_some() {
            let _ = self.events.send(Event::SpeakerRemoved { speaker: key.clone() });
        }
    }

    /// Sends an event that isn't about a speaker's state (e.g. `preferences`) to every watcher.
    pub fn broadcast(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub(crate) fn error(&self, key: &SpeakerKey, error: ErrorBody) {
        let _ = self.events.send(Event::Error { speaker: key.clone(), error });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<SpeakerKey, SpeakerState>> {
        self.speakers.lock().expect("state store lock")
    }
}
