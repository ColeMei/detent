//! Command service (ADR 0005): the only way to change a speaker. Every client (IPC, future
//! hotkeys) calls [`CommandService::execute`] with a protocol [`Command`], so the same rules
//! apply everywhere. Per-speaker policy runs inside each speaker's queue (`speaker.rs`).

use crate::rules::CapMode;
use crate::speaker::{self, Op, Policy, Settings, SpeakerConfig, SpeakerHandle};
use crate::state::StateStore;
use crate::transport::Transport;
use md_protocol::{Command, Data, ErrorBody, ReasonCode, SpeakerKey, SpeakerSnapshot};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Semaphore;
use tokio::time::{Duration, Instant};

type Spawn = Box<dyn Fn(SpeakerConfig, Policy) -> SpeakerHandle + Send + Sync>;

pub struct CommandService {
    inner: Mutex<Inner>,
    store: StateStore,
    spawn: Spawn,
}

struct Inner {
    speakers: BTreeMap<SpeakerKey, SpeakerHandle>,
    default: Option<SpeakerKey>,
    policy: Policy,
}

impl std::fmt::Debug for CommandService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<_> = self.lock().speakers.keys().cloned().collect();
        f.debug_struct("CommandService").field("speakers", &keys).finish_non_exhaustive()
    }
}

impl CommandService {
    /// Starts one task per speaker. Needs a running tokio runtime.
    pub fn start<T: Transport>(
        transport: Arc<T>,
        speakers: Vec<SpeakerConfig>,
        default: Option<SpeakerKey>,
        policy: Policy,
    ) -> Self {
        let store = StateStore::new();
        // Staggered setup (ADR 0007): one speaker in Connecting at a time.
        let gate = Arc::new(Semaphore::new(1));
        let spawn: Spawn = {
            let store = store.clone();
            Box::new(move |cfg, policy| {
                speaker::spawn(transport.clone(), cfg, policy, store.clone(), gate.clone())
            })
        };
        let speakers = speakers.into_iter().map(|cfg| (cfg.key.clone(), spawn(cfg, policy))).collect();
        Self { inner: Mutex::new(Inner { speakers, default, policy }), store, spawn }
    }

    pub fn store(&self) -> &StateStore {
        &self.store
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn deadline(&self) -> Instant {
        Instant::now() + self.lock().policy.deadline
    }

    pub fn keys(&self) -> Vec<SpeakerKey> {
        self.lock().speakers.keys().cloned().collect()
    }

    /// The speaker commands without a `speaker` go to (ADR 0007), if any.
    pub fn default_key(&self) -> Option<SpeakerKey> {
        self.resolve(None).ok().map(|h| h.key)
    }

    /// Executes one command. `watch` only returns the current snapshots; the caller attaches
    /// to [`StateStore::subscribe`] for the stream. Speaker management, preferences and the
    /// GUI belong to the agent, not this service.
    pub async fn execute(&self, command: Command) -> Result<Data, ErrorBody> {
        let deadline = self.deadline();
        let (speaker, op) = match command {
            Command::Speakers | Command::Watch => return Ok(Data::speakers(self.store.all())),
            Command::OpenGui { .. }
            | Command::Paired
            | Command::Pair
            | Command::PairCancel
            | Command::Add { .. }
            | Command::Forget { .. }
            | Command::Preferences
            | Command::SetPreferences { .. }
            | Command::Quit => {
                return Err(ErrorBody::new(ReasonCode::Unsupported, "not handled by the command service"));
            }
            Command::Status { speaker, refresh } => (speaker, Op::Status { refresh }),
            Command::Volume { speaker, change, force, clamp } => {
                let mode = match (force, clamp) {
                    (true, _) => CapMode::Force,
                    (false, true) => CapMode::Clamp,
                    (false, false) => CapMode::Strict,
                };
                (speaker, Op::Volume { change, mode })
            }
            Command::Source { speaker, source } => (speaker, Op::Source(source)),
            Command::Release { speaker, for_secs } => {
                let duration = for_secs.map(Duration::from_secs);
                if duration.is_some_and(|d| d.is_zero() || d > crate::rules::MAX_RELEASE) {
                    return Err(ErrorBody::new(
                        ReasonCode::Invalid,
                        "release duration must be 1 s to 30 days",
                    ));
                }
                (speaker, Op::Release { duration })
            }
            Command::Resume { speaker } => (speaker, Op::Resume),
        };
        let handle = self.resolve(speaker.as_ref())?;
        let snapshot = handle.request(op, deadline).await?;
        Ok(Data::speakers(vec![snapshot]))
    }

    /// Default target (ADR 0007): the configured default, else the only speaker.
    fn resolve(&self, key: Option<&SpeakerKey>) -> Result<SpeakerHandle, ErrorBody> {
        let inner = self.lock();
        let key = match (key, &inner.default) {
            (Some(k), _) | (None, Some(k)) => k,
            (None, None) if inner.speakers.len() == 1 => inner.speakers.keys().next().expect("one speaker"),
            (None, None) if inner.speakers.is_empty() => {
                return Err(ErrorBody::new(
                    ReasonCode::Invalid,
                    "no speakers are configured: add one with `detent-agent add`",
                ));
            }
            (None, None) => {
                let keys: Vec<_> = inner.speakers.keys().map(|k| k.as_str()).collect();
                return Err(ErrorBody::new(
                    ReasonCode::Invalid,
                    format!(
                        "several speakers and none picked; pick one in the panel or the tray menu, or name one: {}",
                        keys.join(", ")
                    ),
                ));
            }
        };
        inner
            .speakers
            .get(key)
            .cloned()
            .ok_or_else(|| ErrorBody::new(ReasonCode::Invalid, format!("unknown speaker '{key}'")))
    }

    /// Starts managing one more speaker (it starts Waiting, or Released per `cfg`).
    pub fn add(&self, cfg: SpeakerConfig) -> Result<SpeakerSnapshot, ErrorBody> {
        let key = cfg.key.clone();
        {
            let mut inner = self.lock();
            if inner.speakers.contains_key(&key) {
                return Err(ErrorBody::new(ReasonCode::Invalid, format!("the key '{key}' is already used")));
            }
            let handle = (self.spawn)(cfg, inner.policy);
            inner.speakers.insert(key.clone(), handle);
        }
        self.store.snapshot(&key).ok_or_else(|| ErrorBody::new(ReasonCode::Internal, "speaker did not start"))
    }

    /// Stops managing a speaker: closes its link (the slot frees) and drops its state. Never
    /// unpairs anything.
    pub async fn forget(&self, key: &SpeakerKey) -> Result<(), ErrorBody> {
        let handle = {
            let mut inner = self.lock();
            if inner.default.as_ref() == Some(key) {
                inner.default = None;
            }
            inner.speakers.remove(key)
        }
        .ok_or_else(|| ErrorBody::new(ReasonCode::Invalid, format!("unknown speaker '{key}'")))?;
        let _ = handle.request(Op::Shutdown, self.deadline()).await;
        self.store.remove(key);
        Ok(())
    }

    /// Applies changed settings to a running speaker.
    pub async fn configure(
        &self,
        key: &SpeakerKey,
        settings: Settings,
    ) -> Result<SpeakerSnapshot, ErrorBody> {
        let handle = self.resolve(Some(key))?;
        handle.request(Op::Configure(settings), self.deadline()).await
    }

    pub fn set_default(&self, key: Option<SpeakerKey>) {
        self.lock().default = key;
    }

    /// The cap for speakers added later; running ones get it through [`Self::configure`].
    pub fn set_volume_cap(&self, cap: u8) {
        self.lock().policy.volume_cap = cap;
    }

    /// Agent exit (ADR 0006): close every link so the slots free; paused flags are untouched.
    pub async fn shutdown(&self) {
        let deadline = self.deadline();
        let handles: Vec<_> = self.lock().speakers.values().cloned().collect();
        let pending: Vec<_> = handles.iter().map(|h| h.request(Op::Shutdown, deadline)).collect();
        for p in pending {
            let _ = p.await;
        }
    }
}
