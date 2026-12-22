//! Speaker management and preferences for clients (`paired`, `add`, `forget`, `preferences`,
//! `set_preferences`). The agent is the only writer of the config files (ADR 0013); changes
//! apply to the running speakers at once. Nothing here pairs or unpairs a device.
//!
//! Speakers that can be added: LE devices bonded to Windows (Gen III) plus Gen II speakers
//! advertising nearby, which need no bond (found by a short scan, opened by public address).

use crate::config::{DeviceEntry, Devices, Preferences, PreferencesFile};
use crate::platform;
use md_core::DeviceRef;
use md_core::service::CommandService;
use md_core::speaker::{Settings, SpeakerConfig};
use md_protocol::{ErrorBody, Event, PairedSpeaker, ReasonCode, SpeakerKey, SpeakerSnapshot};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{info, warn};

/// How long `paired` scans for nearby Gen II speakers at most (it stops ~1 s after one is heard).
const NEARBY_SCAN: std::time::Duration = std::time::Duration::from_secs(10);

/// How long `pair` looks for a speaker in pairing mode.
const PAIR_SCAN: std::time::Duration = std::time::Duration::from_secs(60);

/// Where `paired` finds speakers, and how a new one reaches the transport.
pub enum Catalog {
    Windows(md_windows::ble::WinTransport),
    /// Simulator devices that exist in the sim world but aren't added yet: `(name, device)`.
    Sim(Vec<(String, DeviceRef)>),
}

pub struct Manager {
    service: Arc<CommandService>,
    catalog: Catalog,
    /// Config folder; `None` for a simulator without one (nothing is written).
    dir: Option<PathBuf>,
    /// Keep the Windows sign-in entry in step with `autostart` (the real agent only).
    autostart: bool,
    files: Mutex<Files>,
    /// Nearby Gen II speakers from the last `paired` scan, `(name, device)`; `add` picks from it
    /// without scanning again.
    nearby: std::sync::Mutex<Vec<(String, String)>>,
    /// `Some` while a `pair` runs; holds its stop signal until the look ends or is cancelled.
    pairing: std::sync::Mutex<Option<Option<tokio::sync::oneshot::Sender<()>>>>,
}

struct Files {
    prefs: Preferences,
    devices: Devices,
}

fn err(code: ReasonCode, message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(code, message)
}

fn internal(e: anyhow::Error) -> ErrorBody {
    err(ReasonCode::Internal, format!("{e:#}"))
}

impl Manager {
    pub fn new(
        service: Arc<CommandService>,
        catalog: Catalog,
        dir: Option<PathBuf>,
        autostart: bool,
        prefs: Preferences,
        devices: Devices,
    ) -> Arc<Manager> {
        Arc::new(Manager {
            service,
            catalog,
            dir,
            autostart,
            files: Mutex::new(Files { prefs, devices }),
            nearby: std::sync::Mutex::default(),
            pairing: std::sync::Mutex::default(),
        })
    }

    pub async fn preferences(&self) -> Preferences {
        self.files.lock().await.prefs.clone()
    }

    /// Speakers that can be added (paired, or nearby Gen II), supported-looking names first.
    /// Scans for nearby speakers first, without holding the config lock.
    pub async fn paired(&self) -> Result<Vec<PairedSpeaker>, ErrorBody> {
        if let Catalog::Windows(_) = &self.catalog {
            let found = md_windows::ble::nearby_gen2(NEARBY_SCAN).await;
            *self.nearby.lock().unwrap_or_else(|e| e.into_inner()) =
                found.into_iter().map(|d| (d.name, d.device.expose().to_string())).collect();
        }
        let files = self.files.lock().await;
        self.candidates(&files.devices).await
    }

    /// Pairs a Gen III speaker in pairing mode (LE control identity only) and returns it, ready
    /// for `add`. Waits up to a minute for one to show up; `pair_cancel` stops the wait. Only on
    /// an explicit user action: it changes a Windows pairing.
    pub async fn pair(&self) -> Result<PairedSpeaker, ErrorBody> {
        let (tx, cancel) = tokio::sync::oneshot::channel();
        {
            let mut slot = self.pairing.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_some() {
                return Err(err(ReasonCode::Invalid, "Detent is already pairing a speaker."));
            }
            *slot = Some(Some(tx));
        }
        // Clears the slot however this ends, including a dropped request.
        struct Done<'a>(&'a std::sync::Mutex<Option<Option<tokio::sync::oneshot::Sender<()>>>>);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
        }
        let _done = Done(&self.pairing);
        self.pair_inner(cancel).await
    }

    async fn pair_inner(
        &self,
        cancel: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<PairedSpeaker, ErrorBody> {
        let cancelled = || err(ReasonCode::Invalid, "Pairing was cancelled.");
        let (name, device) = match &self.catalog {
            Catalog::Windows(_) => {
                let found = tokio::select! {
                    f = md_windows::ble::find_pairing_gen3(PAIR_SCAN) => f,
                    _ = cancel => return Err(cancelled()),
                };
                let Some(candidate) = found else {
                    return Err(err(
                        ReasonCode::Unreachable,
                        "No speaker in pairing mode was found. Hold its source button until the Bluetooth light pulses, then try again.",
                    ));
                };
                info!("pairing a speaker (LE control identity)");
                let paired = md_windows::ble::pair_le(&candidate)
                    .await
                    .map_err(|e| err(ReasonCode::Unreachable, format!("Windows couldn't pair it: {e}")))?;
                info!("paired");
                (paired.name, paired.device.expose().to_string())
            }
            Catalog::Sim(list) => {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                    _ = cancel => return Err(cancelled()),
                }
                let files = self.files.lock().await;
                let (n, d) = list
                    .iter()
                    .find(|(_, d)| files.devices.is_bound(d.expose()).is_none())
                    .ok_or_else(|| err(ReasonCode::Unreachable, "No speaker in pairing mode was found."))?;
                (n.clone(), d.expose().to_string())
            }
        };
        Ok(PairedSpeaker { supported: platform::looks_like_marshall(&name), name, device })
    }

    /// Stops a `pair` that is still looking; a pairing already under way finishes.
    pub fn pair_cancel(&self) {
        if let Some(tx) =
            self.pairing.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(Option::take)
        {
            let _ = tx.send(());
        }
    }

    async fn candidates(&self, devices: &Devices) -> Result<Vec<PairedSpeaker>, ErrorBody> {
        let all: Vec<(String, String)> = match &self.catalog {
            Catalog::Windows(_) => {
                let mut all: Vec<(String, String)> = md_windows::ble::paired_le_devices()
                    .await
                    .map_err(|e| err(ReasonCode::Unreachable, e.to_string()))?
                    .into_iter()
                    .map(|d| (d.name, d.device.expose().to_string()))
                    .collect();
                all.extend(self.nearby.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned());
                all
            }
            Catalog::Sim(list) => list.iter().map(|(n, d)| (n.clone(), d.expose().to_string())).collect(),
        };
        let mut out: Vec<_> = all
            .into_iter()
            .filter(|(_, device)| devices.is_bound(device).is_none())
            .map(|(name, device)| PairedSpeaker {
                supported: platform::looks_like_marshall(&name),
                name,
                device,
            })
            .collect();
        out.sort_by_key(|p| !p.supported);
        Ok(out)
    }

    /// Adds a paired speaker under a key derived from its name.
    pub async fn add(&self, device: &str, name: Option<String>) -> Result<SpeakerSnapshot, ErrorBody> {
        let mut files = self.files.lock().await;
        let found =
            self.candidates(&files.devices).await?.into_iter().find(|p| p.device == device).ok_or_else(
                || {
                    err(
                        ReasonCode::Invalid,
                        "that speaker isn't available (not paired or nearby) or is already added",
                    )
                },
            )?;
        let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        let mut prefs = files.prefs.clone();
        let key = unique_key(&platform::suggest_key(&found.name), |k| {
            files.devices.speakers.contains_key(k) || self.service.keys().iter().any(|s| s.as_str() == k)
        })?;
        if let Some(n) = &name {
            prefs.speakers.entry(key.clone()).or_default().name = Some(n.clone());
            prefs.validate().map_err(|e| err(ReasonCode::Invalid, e))?;
        }
        // The first speaker stays picked once a second one arrives, so commands without a
        // speaker (tray wheel, shortcuts, `detent volume`) keep going where they went before.
        if prefs.default_speaker.is_none()
            && let [only] = self.service.keys().as_slice()
        {
            prefs.default_speaker = Some(only.clone());
        }
        let mut devices = Devices { speakers: files.devices.speakers.clone() };
        devices
            .bind(&key, DeviceEntry { device: found.device.clone(), windows_name: Some(found.name.clone()) });
        if let Some(dir) = &self.dir {
            devices.save(dir).map_err(internal)?;
            if prefs != files.prefs {
                prefs.save(dir).map_err(internal)?;
            }
        }
        let device = DeviceRef::new(found.device.clone());
        if let Catalog::Windows(t) = &self.catalog {
            t.bind(&device, found.name.clone());
        }
        let cfg = SpeakerConfig {
            key: key.clone(),
            name,
            device,
            released: false,
            release_for: None,
            limit: prefs.limit(&key),
        };
        let snapshot = self.service.add(cfg)?;
        let prefs_changed = prefs != files.prefs;
        if prefs.default_speaker != files.prefs.default_speaker {
            self.service.set_default(prefs.default_speaker.clone());
        }
        files.devices = devices;
        files.prefs = prefs;
        if prefs_changed {
            self.announce(&files.prefs);
        }
        info!(speaker = %key, "speaker added");
        Ok(snapshot)
    }

    /// Stops controlling a speaker and removes its binding. The Windows pairing stays.
    pub async fn forget(&self, key: &SpeakerKey) -> Result<(), ErrorBody> {
        let mut files = self.files.lock().await;
        self.service.forget(key).await?;
        let entry = files.devices.speakers.get(key.as_str()).cloned();
        files.devices.remove(key);
        let mut prefs = files.prefs.clone();
        prefs.speakers.remove(key);
        platform::keep_one_picked(&mut prefs, &self.service.keys());
        self.service.set_default(prefs.default_speaker.clone());
        if let Some(dir) = &self.dir {
            files.devices.save(dir).map_err(internal)?;
            prefs.save(dir).map_err(internal)?;
        }
        if let (Catalog::Windows(t), Some(e)) = (&self.catalog, entry) {
            t.unbind(&DeviceRef::new(e.device));
        }
        if prefs != files.prefs {
            files.prefs = prefs;
            self.announce(&files.prefs);
        }
        info!(speaker = %key, "speaker forgotten (Windows pairing unchanged)");
        Ok(())
    }

    /// Replaces the preferences and applies them at once.
    pub async fn set_preferences(&self, mut new: Preferences) -> Result<Preferences, ErrorBody> {
        new.validate().map_err(|e| err(ReasonCode::Invalid, e))?;
        let keys = self.service.keys();
        if let Some(k) = new.default_speaker.as_ref().filter(|k| !keys.contains(k)) {
            return Err(err(ReasonCode::Invalid, format!("default_speaker: unknown speaker '{k}'")));
        }
        platform::keep_one_picked(&mut new, &keys);
        let mut files = self.files.lock().await;
        let old = files.prefs.clone();
        if new == old {
            return Ok(new);
        }
        if self.autostart && new.autostart != old.autostart {
            set_autostart(new.autostart).map_err(internal)?;
        }
        if let Some(dir) = &self.dir {
            new.save(dir).map_err(internal)?;
        }
        self.service.set_default(new.default_speaker.clone());
        self.service.set_volume_cap(new.volume_cap);
        for key in &keys {
            let settings = |p: &Preferences| Settings {
                name: p.name(key),
                limit: p.limit(key),
                volume_cap: p.volume_cap,
            };
            if settings(&new) != settings(&old)
                && let Err(e) = self.service.configure(key, settings(&new)).await
            {
                warn!(speaker = %key, "applying preferences: {}", e.message);
            }
        }
        files.prefs = new;
        self.announce(&files.prefs);
        info!("preferences changed");
        Ok(files.prefs.clone())
    }

    fn announce(&self, prefs: &Preferences) {
        self.service.store().broadcast(Event::Preferences { preferences: prefs.clone() });
    }
}

/// `base`, else `base-2`, `base-3`, … (keys are at most 32 characters).
fn unique_key(base: &str, taken: impl Fn(&str) -> bool) -> Result<SpeakerKey, ErrorBody> {
    (1..100)
        .map(|n| if n == 1 { base.to_string() } else { format!("{}-{n}", &base[..base.len().min(28)]) })
        .find(|k| !taken(k))
        .and_then(|k| SpeakerKey::new(&k).ok())
        .ok_or_else(|| err(ReasonCode::Invalid, "no free key for this speaker"))
}

fn set_autostart(on: bool) -> anyhow::Result<()> {
    use md_windows::autostart as reg;
    if on {
        let exe = std::env::current_exe()?;
        reg::enable(&reg::command_line(&exe))?;
    } else {
        reg::disable()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn unique_keys() {
        let k = super::unique_key("woburn-iii", |k| k == "woburn-iii").unwrap();
        assert_eq!(k.as_str(), "woburn-iii-2");
        assert_eq!(super::unique_key("desk", |_| false).unwrap().as_str(), "desk");
    }
}
