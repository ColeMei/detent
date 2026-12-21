//! WinRT Bluetooth LE transport (ADR 0005 "dumb transport": plain GATT, nothing Marshall).
//!
//! Mirrors what Phase 1 verified on Woburn III fw 8.2.4 (`experiments/ble/hold.py`):
//! - open the **paired LE record** by its Windows device id, then a `GattSession` with
//!   `MaintainConnection` = a standing OS connection request (ADR 0006 Waiting);
//! - a Gen II speaker (Acton II) needs no bond and is opened by its **public LE address**
//!   instead ([`address_ref`], found by [`nearby_gen2`]); it is never paired, because its public
//!   address is likely shared with its Classic audio identity;
//! - uncached reads, writes with response, notifications via the CCCD;
//! - release = close **every** object (session, services, device) and unregister handlers, so the
//!   control slot frees in ~4.5 s. A leftover device object keeps the link ~35 s.
//!
//! Presence is a short active advert scan (never connects): see [`WinTransport::presence`].
//!
//! Never pairs, unpairs or touches the Classic identity. Device ids are never logged.

use md_core::transport::{Events, Link, LinkEvent, Sighting, Transport, TransportError};
use md_core::{Characteristic, DeviceRef, Uuid};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEAdvertisementWatcherStatus, BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattClientCharacteristicConfigurationDescriptorValue, GattCommunicationStatus,
    GattDeviceService, GattSession, GattValueChangedEventArgs, GattWriteOption,
};
use windows::Devices::Bluetooth::{
    BluetoothAddressType, BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationCustomPairing, DevicePairingKinds, DevicePairingProtectionLevel,
    DevicePairingRequestedEventArgs, DevicePairingResultStatus,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::core::{GUID, HSTRING, IInspectable, Ref};

/// Initialises the Windows Runtime for this process (multithreaded apartment). Call once at start.
pub fn init_winrt() {
    // SAFETY: plain apartment initialisation; "already initialised" results are fine to ignore.
    unsafe {
        let _ =
            windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
}

fn failed(e: windows::core::Error) -> TransportError {
    TransportError::Failed(format!("WinRT error 0x{:08x}", e.code().0))
}

fn status(s: GattCommunicationStatus, what: &str) -> Result<(), TransportError> {
    match s {
        GattCommunicationStatus::Success => Ok(()),
        GattCommunicationStatus::Unreachable => Err(TransportError::Unreachable),
        other => Err(TransportError::Failed(format!("{what}: GATT status {}", other.0))),
    }
}

fn guid(u: Uuid) -> GUID {
    GUID::from_u128(u.as_u128())
}

/// A paired LE device as Windows lists it.
#[derive(Debug, Clone)]
pub struct PairedDevice {
    /// Friendly name, e.g. `WOBURN III [LE]`.
    pub name: String,
    /// The Windows device id. Private: store only in local config (ADR 0013).
    pub device: DeviceRef,
}

/// Lists LE devices bonded to Windows (read-only; no scan, no pairing).
pub async fn paired_le_devices() -> Result<Vec<PairedDevice>, TransportError> {
    let selector = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true).map_err(failed)?;
    let all = DeviceInformation::FindAllAsyncAqsFilter(&selector).map_err(failed)?.await.map_err(failed)?;
    let mut out = vec![];
    for info in all {
        out.push(PairedDevice {
            name: info.Name().map_err(failed)?.to_string(),
            device: DeviceRef::new(info.Id().map_err(failed)?.to_string()),
        });
    }
    Ok(out)
}

/// Gen III control service (16-bit `fccd`, SIG base) and Zound's company id in its adverts.
const CONTROL_SERVICE: u128 = 0x0000fccd_0000_1000_8000_00805f9b34fb;
const ZOUND_COMPANY: u16 = 0x065a;
/// Gen II control service (`FE8F`) and the company id in its adverts (Acton II fw 7.1.9).
const GEN2_SERVICE: u128 = 0x0000fe8f_0000_1000_8000_00805f9b34fb;
const GEN2_COMPANY: u16 = 0x0812;

/// Device ids of speakers opened by public address (Gen II) instead of a Windows bond id.
const ADDRESS_PREFIX: &str = "le-public:";

/// The device reference for a speaker reached by its public LE address. Private like any
/// device id: stored only in local config, never logged (ADR 0013).
pub fn address_ref(address: u64) -> DeviceRef {
    DeviceRef::new(format!("{ADDRESS_PREFIX}{address:012x}"))
}

fn address_of(device: &DeviceRef) -> Option<u64> {
    let hex = device.expose().strip_prefix(ADDRESS_PREFIX)?;
    (hex.len() == 12).then(|| u64::from_str_radix(hex, 16).ok()).flatten()
}
/// Google Fast Pair service (`fe2c`): the companion advert, present while the speaker is on.
const FAST_PAIR: u16 = 0xfe2c;

/// [`Transport`] over WinRT. Knows each bound speaker's Windows name, only to recognise its
/// adverts in a presence scan. Clones share the bindings.
#[derive(Debug, Default, Clone)]
pub struct WinTransport {
    names: Arc<Mutex<HashMap<String, String>>>,
}

impl WinTransport {
    /// `bindings`: (device, Windows name) for every bound speaker.
    pub fn new(bindings: impl IntoIterator<Item = (DeviceRef, String)>) -> Self {
        let names = bindings.into_iter().map(|(d, n)| (d.expose().to_string(), n)).collect();
        Self { names: Arc::new(Mutex::new(names)) }
    }

    /// A speaker added while the agent runs.
    pub fn bind(&self, device: &DeviceRef, name: String) {
        self.names().insert(device.expose().to_string(), name);
    }

    pub fn unbind(&self, device: &DeviceRef) {
        self.names().remove(device.expose());
    }

    fn names(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.names.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Several bound speakers share this name: their companion adverts can't be told apart.
    fn shared_name(&self, name: &str) -> bool {
        self.names().values().filter(|n| same_name(n, name)).count() > 1
    }
}

/// Advert names may carry Windows' ` [LE]` suffix or not; compare without it.
fn same_name(a: &str, b: &str) -> bool {
    let base = |s: &str| s.trim().trim_end_matches("[LE]").trim().to_lowercase();
    !a.trim().is_empty() && base(a) == base(b)
}

/// What one advertiser (address) showed during a scan. Name and service data can arrive in
/// separate packets (advert vs scan response), so they are merged per address.
#[derive(Default, Clone)]
struct Advertiser {
    /// Private; never logged (no `Debug`).
    address: u64,
    /// The address is public (stable); random addresses can't be stored.
    public: bool,
    connectable: bool,
    /// Packets with the Gen II service (`FE8F`).
    gen2_packets: u32,
    /// Zound manufacturer data said "pairing mode" (byte 8 = 1, Woburn III fw 8.2.4).
    pairing_mode: bool,
    name: Option<String>,
    packets: u32,
    control_packets: u32,
    companion_packets: u32,
    first_control_ms: Option<u64>,
    first_companion_ms: Option<u64>,
    rssi_min: i16,
    rssi_max: i16,
}

impl Advertiser {
    fn control(&self) -> bool {
        self.control_packets > 0
    }
    fn companion(&self) -> bool {
        self.companion_packets > 0
    }
}

type Seen = Arc<Mutex<HashMap<u64, Advertiser>>>;

fn record(
    seen: &Mutex<HashMap<u64, Advertiser>>,
    started: std::time::Instant,
    args: &BluetoothLEAdvertisementReceivedEventArgs,
) -> windows::core::Result<()> {
    let addr = args.BluetoothAddress()?;
    let rssi = args.RawSignalStrengthInDBm()?;
    let adv = args.Advertisement()?;
    let name = adv.LocalName()?.to_string();
    let public = args.BluetoothAddressType()? == BluetoothAddressType::Public;
    let connectable = args.IsConnectable().unwrap_or(true);
    let mut control = false;
    let mut companion = false;
    let mut gen2 = false;
    for u in adv.ServiceUuids()? {
        let u = u.to_u128();
        control |= u == CONTROL_SERVICE || u == GEN2_SERVICE;
        gen2 |= u == GEN2_SERVICE;
        companion |= u == md_core::Uuid::sig(FAST_PAIR).as_u128();
    }
    let mut pairing_mode = false;
    for m in adv.ManufacturerData()? {
        let company = m.CompanyId()?;
        control |= company == ZOUND_COMPANY || company == GEN2_COMPANY;
        if company == ZOUND_COMPANY {
            let data = bytes(&m.Data()?).unwrap_or_default();
            pairing_mode |= data.get(8) == Some(&1);
        }
    }
    for section in adv.DataSections()? {
        // 0x16: service data, 16-bit UUID first (little endian).
        if section.DataType()? == 0x16 {
            let data = bytes(&section.Data()?).unwrap_or_default();
            companion |= data.get(..2) == Some(&FAST_PAIR.to_le_bytes()[..]);
        }
    }
    let ms = started.elapsed().as_millis() as u64;
    let mut map = seen.lock().expect("scan map");
    let a = map.entry(addr).or_insert_with(|| Advertiser {
        address: addr,
        rssi_min: rssi,
        rssi_max: rssi,
        ..Default::default()
    });
    if !name.is_empty() {
        a.name = Some(name);
    }
    a.packets += 1;
    a.public |= public;
    a.connectable |= connectable;
    a.pairing_mode |= pairing_mode;
    if gen2 {
        a.gen2_packets += 1;
    }
    a.rssi_min = a.rssi_min.min(rssi);
    a.rssi_max = a.rssi_max.max(rssi);
    if control {
        a.control_packets += 1;
        a.first_control_ms.get_or_insert(ms);
    }
    if companion {
        a.companion_packets += 1;
        a.first_companion_ms.get_or_insert(ms);
    }
    Ok(())
}

/// A running active advertisement watcher. Never connects.
struct Scanner {
    watcher: BluetoothLEAdvertisementWatcher,
    token: i64,
    seen: Seen,
}

impl Scanner {
    fn start() -> Option<Scanner> {
        let seen: Seen = Arc::default();
        let started = std::time::Instant::now();
        let watcher = BluetoothLEAdvertisementWatcher::new().ok()?;
        watcher.SetScanningMode(BluetoothLEScanningMode::Active).ok()?;
        let token = {
            let sink = seen.clone();
            let handler = TypedEventHandler::<
                BluetoothLEAdvertisementWatcher,
                BluetoothLEAdvertisementReceivedEventArgs,
            >::new(
                move |_, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
                    if let Some(a) = args.as_ref() {
                        let _ = record(&sink, started, a);
                    }
                    Ok(())
                },
            );
            watcher.Received(&handler).ok()?
        };
        watcher.Start().ok()?;
        Some(Scanner { watcher, token, seen })
    }

    fn aborted(&self) -> bool {
        self.watcher.Status().ok() == Some(BluetoothLEAdvertisementWatcherStatus::Aborted)
    }

    fn snapshot(&self) -> Vec<Advertiser> {
        self.seen.lock().expect("scan map").values().cloned().collect()
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        let _ = self.watcher.Stop();
        let _ = self.watcher.RemoveReceived(self.token);
    }
}

/// One scan, summarised for diagnostics (`detent-agent scan`). No addresses.
#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub control_packets: u32,
    pub companion_packets: u32,
    pub first_control_ms: Option<u64>,
    pub first_companion_ms: Option<u64>,
    /// RSSI range (dBm) of the matched control / companion advertisers.
    pub control_rssi: Option<(i16, i16)>,
    pub companion_rssi: Option<(i16, i16)>,
    /// Distinct matched advertisers with companion data (more than one: ambiguous).
    pub companion_advertisers: usize,
    /// Advertisers with control or companion data but no (matching) name: evidence the name
    /// filter can't attribute.
    pub unnamed_control: usize,
    pub unnamed_companion: usize,
}

/// Which advertisers belong to the speaker: by public address (Gen II) or by name (Gen III,
/// whose bond's random address can't be matched to adverts).
enum Match<'a> {
    Name(&'a str),
    Address(u64),
}

impl Match<'_> {
    fn ours(&self, a: &Advertiser) -> bool {
        match self {
            Match::Name(name) => a.name.as_deref().is_some_and(|n| same_name(n, name)),
            Match::Address(addr) => a.address == *addr,
        }
    }
}

fn report(all: &[Advertiser], m: Match<'_>) -> ScanReport {
    let ours: Vec<&Advertiser> = all.iter().filter(|a| m.ours(a)).collect();
    let range = |it: Vec<&&Advertiser>| {
        it.iter().map(|a| (a.rssi_min, a.rssi_max)).reduce(|x, y| (x.0.min(y.0), x.1.max(y.1)))
    };
    let unnamed: Vec<&Advertiser> = all.iter().filter(|a| a.name.is_none()).collect();
    ScanReport {
        control_packets: ours.iter().map(|a| a.control_packets).sum(),
        companion_packets: ours.iter().map(|a| a.companion_packets).sum(),
        first_control_ms: ours.iter().filter_map(|a| a.first_control_ms).min(),
        first_companion_ms: ours.iter().filter_map(|a| a.first_companion_ms).min(),
        control_rssi: range(ours.iter().filter(|a| a.control()).collect()),
        companion_rssi: range(ours.iter().filter(|a| a.companion()).collect()),
        companion_advertisers: ours.iter().filter(|a| a.companion()).count(),
        unnamed_control: unnamed.iter().filter(|a| a.control()).count(),
        unnamed_companion: unnamed.iter().filter(|a| a.companion()).count(),
    }
}

/// Listens for the full `window` and reports what the speaker named `name` advertised.
/// `None` if no scan is possible (Bluetooth off).
pub async fn observe(name: &str, window: std::time::Duration) -> Option<ScanReport> {
    let scanner = Scanner::start()?;
    let until = tokio::time::Instant::now() + window;
    while tokio::time::Instant::now() < until {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if scanner.aborted() {
            return None;
        }
    }
    Some(report(&scanner.snapshot(), Match::Name(name)))
}

/// A Gen II speaker advertising nearby that can be added without pairing.
#[derive(Debug, Clone)]
pub struct NearbyDevice {
    /// Advertised name, e.g. `ACTON II`.
    pub name: String,
    /// [`address_ref`] of its public address. Private: store only in local config (ADR 0013).
    pub device: DeviceRef,
}

/// Scans for up to `window` and lists connectable Gen II speakers (`FE8F`) on a public
/// address, stopping 1 s after the first one is heard (adverts come in bursts ~6 s apart at
/// -95 dBm: Acton II, Phase 4 A2). Never connects or pairs. Empty if no scan is possible
/// (Bluetooth off). A speaker whose slot is held by another device doesn't advertise.
pub async fn nearby_gen2(window: std::time::Duration) -> Vec<NearbyDevice> {
    let Some(scanner) = Scanner::start() else {
        return vec![];
    };
    let found = |all: Vec<Advertiser>| -> Vec<NearbyDevice> {
        all.into_iter()
            .filter(|a| a.gen2_packets > 0 && a.public && a.connectable)
            .filter_map(|a| Some(NearbyDevice { name: a.name.clone()?, device: address_ref(a.address) }))
            .collect()
    };
    let start = tokio::time::Instant::now();
    let mut heard: Option<tokio::time::Instant> = None;
    while start.elapsed() < window && heard.is_none_or(|t| t.elapsed() < std::time::Duration::from_secs(1)) {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if scanner.aborted() {
            return vec![];
        }
        if heard.is_none() && !found(scanner.snapshot()).is_empty() {
            heard = Some(tokio::time::Instant::now());
        }
    }
    let mut out = found(scanner.snapshot());
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A Gen III speaker's LE control identity advertising pairing mode: random address, control
/// service or Zound data, no Gen II service.
#[derive(Clone)]
pub struct PairingCandidate {
    /// Private; never logged (no `Debug`).
    address: u64,
    /// Advertised name, e.g. `WOBURN III`.
    pub name: String,
}

/// Scans for up to `window` for a Gen III speaker in pairing mode (spec: Bluetooth source, hold
/// the source button until the Bluetooth light pulses). `None` if none showed up or no scan is
/// possible. Never connects.
pub async fn find_pairing_gen3(window: std::time::Duration) -> Option<PairingCandidate> {
    let scanner = Scanner::start()?;
    let start = tokio::time::Instant::now();
    while start.elapsed() < window {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if scanner.aborted() {
            return None;
        }
        let mut found: Vec<Advertiser> = scanner
            .snapshot()
            .into_iter()
            .filter(|a| a.pairing_mode && a.control() && a.gen2_packets == 0 && !a.public && a.connectable)
            .filter(|a| a.name.is_some())
            .collect();
        found.sort_by_key(|a| std::cmp::Reverse(a.rssi_max));
        if let Some(a) = found.into_iter().next() {
            return Some(PairingCandidate { address: a.address, name: a.name.unwrap_or_default() });
        }
    }
    None
}

/// Pairs a speaker's LE control identity with Windows: custom pairing, `ConfirmOnly`, at
/// `Encryption` (verified on Woburn III fw 8.2.4). Accepts only a confirm-only request, so a
/// device asking for a PIN or anything else is refused. Only a random-address LE identity is
/// opened, so the Classic audio identity is never touched. Changes a Windows pairing: call
/// only on an explicit user action.
pub async fn pair_le(candidate: &PairingCandidate) -> Result<PairedDevice, TransportError> {
    let le = BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(
        candidate.address,
        BluetoothAddressType::Random,
    )
    .map_err(failed)?
    .await
    .map_err(|_| TransportError::Unreachable)?;
    let result = async {
        let info = le.DeviceInformation().map_err(failed)?;
        let pairing = info.Pairing().map_err(failed)?;
        let found = PairedDevice {
            name: le.Name().map(|n| n.to_string()).unwrap_or_else(|_| candidate.name.clone()),
            device: DeviceRef::new(info.Id().map_err(failed)?.to_string()),
        };
        if pairing.IsPaired().map_err(failed)? {
            return Ok(found);
        }
        let custom = pairing.Custom().map_err(failed)?;
        // COM handler objects aren't Send: create and register without holding across an await.
        let token = {
            let handler =
                TypedEventHandler::<DeviceInformationCustomPairing, DevicePairingRequestedEventArgs>::new(
                    |_, args: Ref<DevicePairingRequestedEventArgs>| {
                        if let Some(a) = args.as_ref()
                            && a.PairingKind()? == DevicePairingKinds::ConfirmOnly
                        {
                            a.Accept()?;
                        }
                        Ok(())
                    },
                );
            custom.PairingRequested(&handler).map_err(failed)?
        };
        let op = custom
            .PairWithProtectionLevelAsync(
                DevicePairingKinds::ConfirmOnly,
                DevicePairingProtectionLevel::Encryption,
            )
            .map_err(failed);
        let outcome = match op {
            Ok(op) => tokio::time::timeout(std::time::Duration::from_secs(30), op).await,
            Err(e) => {
                let _ = custom.RemovePairingRequested(token);
                return Err(e);
            }
        };
        let _ = custom.RemovePairingRequested(token);
        let status = outcome
            .map_err(|_| TransportError::Failed("pairing timed out".into()))?
            .map_err(failed)?
            .Status()
            .map_err(failed)?;
        if status == DevicePairingResultStatus::Paired || status == DevicePairingResultStatus::AlreadyPaired {
            Ok(found)
        } else {
            Err(TransportError::Failed(format!("pairing failed ({})", status.0)))
        }
    }
    .await;
    let _ = le.Close();
    result
}

impl std::fmt::Debug for PairingCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingCandidate").field("name", &self.name).finish_non_exhaustive()
    }
}

impl Transport for WinTransport {
    type Link = WinLink;

    async fn connect(&self, device: &DeviceRef) -> Result<(WinLink, Events), TransportError> {
        let le = match address_of(device) {
            // Gen II: no bond; Windows opens the device by its public address.
            Some(address) => BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(
                address,
                BluetoothAddressType::Public,
            ),
            None => BluetoothLEDevice::FromIdAsync(&HSTRING::from(device.expose())),
        }
        .map_err(failed)?
        .await
        .map_err(failed)?;
        let session = GattSession::FromDeviceIdAsync(&le.BluetoothDeviceId().map_err(failed)?)
            .map_err(failed)?
            .await
            .map_err(failed)?;
        session.SetMaintainConnection(true).map_err(failed)?;

        let (events_tx, events_rx) = unbounded_channel();
        let (status_tx, mut status_rx) = watch::channel(le.ConnectionStatus().map_err(failed)?);
        let up = Arc::new(AtomicBool::new(false));
        // COM handler objects aren't Send: create and register them without holding them across an await.
        let token = {
            let (tx, up) = (events_tx.clone(), up.clone());
            let handler = TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(
                move |d: Ref<BluetoothLEDevice>, _| {
                    if let Some(d) = d.as_ref() {
                        let s = d.ConnectionStatus()?;
                        let _ = status_tx.send(s);
                        if s == BluetoothConnectionStatus::Disconnected && up.swap(false, Ordering::SeqCst) {
                            let _ = tx.send(LinkEvent::Dropped);
                        }
                    }
                    Ok(())
                },
            );
            le.ConnectionStatusChanged(&handler).map_err(failed)?
        };
        // From here the link object owns cleanup, also if this future is cancelled while waiting.
        let link = WinLink {
            name: le.Name().ok().map(|n| n.to_string()),
            device: Some(le),
            session: Some(session),
            status_token: Some(token),
            services: vec![],
            chars: HashMap::new(),
            notify_tokens: vec![],
            events: events_tx,
        };
        // Standing request: Windows connects when the speaker's slot is free (ADR 0006).
        while *status_rx.borrow_and_update() != BluetoothConnectionStatus::Connected {
            if status_rx.changed().await.is_err() {
                return Err(TransportError::Unreachable);
            }
        }
        up.store(true, Ordering::SeqCst);
        Ok((link, events_rx))
    }

    /// Active advert scan for up to `window`, matched by the speaker's public address (Gen II)
    /// or its Windows name (Gen III: the bond's random address can't be matched to adverts).
    /// Reports evidence only; `md_core::rules` interprets it. `None` if the watcher can't run
    /// (Bluetooth off) or the name is unknown.
    async fn presence(&self, device: &DeviceRef, window: std::time::Duration) -> Option<Sighting> {
        let address = address_of(device);
        let name = match address {
            Some(_) => String::new(),
            None => self.names().get(device.expose())?.clone(),
        };
        let scanner = Scanner::start()?;
        let start = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            if scanner.aborted() {
                return None; // radio off or unavailable
            }
            let m = match address {
                Some(a) => Match::Address(a),
                None => Match::Name(&name),
            };
            let r = report(&scanner.snapshot(), m);
            let listened = start.elapsed();
            // One control packet settles it (the slot is free); otherwise listen the full window.
            if r.control_packets > 0 || listened >= window {
                return Some(Sighting {
                    control: r.control_packets,
                    companion: r.companion_packets,
                    ambiguous: r.companion_advertisers > 1 || (address.is_none() && self.shared_name(&name)),
                    listened,
                });
            }
        }
    }
}

/// A live WinRT link. Dropping it closes everything too (cancellation-safe).
#[derive(Debug)]
pub struct WinLink {
    name: Option<String>,
    device: Option<BluetoothLEDevice>,
    session: Option<GattSession>,
    status_token: Option<i64>,
    services: Vec<(Uuid, GattDeviceService)>,
    chars: HashMap<Characteristic, GattCharacteristic>,
    notify_tokens: Vec<(GattCharacteristic, i64)>,
    events: UnboundedSender<LinkEvent>,
}

impl WinLink {
    async fn characteristic(&mut self, ch: Characteristic) -> Result<GattCharacteristic, TransportError> {
        if let Some(c) = self.chars.get(&ch) {
            return Ok(c.clone());
        }
        let service = match self.services.iter().find(|(u, _)| *u == ch.service) {
            Some((_, s)) => s.clone(),
            None => {
                let device = self.device.as_ref().ok_or(TransportError::Unreachable)?;
                let r = device
                    .GetGattServicesForUuidWithCacheModeAsync(guid(ch.service), BluetoothCacheMode::Uncached)
                    .map_err(failed)?
                    .await
                    .map_err(failed)?;
                status(r.Status().map_err(failed)?, "service discovery")?;
                let s = r
                    .Services()
                    .map_err(failed)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| TransportError::Failed(format!("service {} not found", ch.service)))?;
                self.services.push((ch.service, s.clone()));
                s
            }
        };
        let r = service
            .GetCharacteristicsForUuidWithCacheModeAsync(
                guid(ch.characteristic),
                BluetoothCacheMode::Uncached,
            )
            .map_err(failed)?
            .await
            .map_err(failed)?;
        status(r.Status().map_err(failed)?, "characteristic discovery")?;
        let c = r.Characteristics().map_err(failed)?.into_iter().next().ok_or_else(|| {
            TransportError::Failed(format!("characteristic {} not found", ch.characteristic))
        })?;
        self.chars.insert(ch, c.clone());
        Ok(c)
    }

    fn release(&mut self) {
        for (c, token) in self.notify_tokens.drain(..) {
            let _ = c.RemoveValueChanged(token);
        }
        self.chars.clear();
        for (_, s) in self.services.drain(..) {
            let _ = s.Close();
        }
        if let Some(s) = self.session.take() {
            let _ = s.SetMaintainConnection(false);
            let _ = s.Close();
        }
        if let Some(d) = self.device.take() {
            if let Some(t) = self.status_token.take() {
                let _ = d.RemoveConnectionStatusChanged(t);
            }
            let _ = d.Close();
        }
    }
}

fn bytes(buffer: &IBuffer) -> Result<Vec<u8>, TransportError> {
    let reader = DataReader::FromBuffer(buffer).map_err(failed)?;
    let mut out = vec![0u8; reader.UnconsumedBufferLength().map_err(failed)? as usize];
    reader.ReadBytes(&mut out).map_err(failed)?;
    Ok(out)
}

impl Link for WinLink {
    fn device_name(&self) -> Option<String> {
        self.name.clone()
    }

    async fn services(&mut self) -> Result<Vec<Uuid>, TransportError> {
        let device = self.device.as_ref().ok_or(TransportError::Unreachable)?;
        let r = device
            .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .map_err(failed)?
            .await
            .map_err(failed)?;
        status(r.Status().map_err(failed)?, "service discovery")?;
        for s in r.Services().map_err(failed)? {
            let u = Uuid(s.Uuid().map_err(failed)?.to_u128());
            if !self.services.iter().any(|(k, _)| *k == u) {
                self.services.push((u, s));
            }
        }
        Ok(self.services.iter().map(|(u, _)| *u).collect())
    }

    async fn read(&mut self, ch: Characteristic) -> Result<Vec<u8>, TransportError> {
        let c = self.characteristic(ch).await?;
        let r = c
            .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .map_err(failed)?
            .await
            .map_err(failed)?;
        status(r.Status().map_err(failed)?, "read")?;
        bytes(&r.Value().map_err(failed)?)
    }

    async fn write(&mut self, ch: Characteristic, value: Vec<u8>) -> Result<(), TransportError> {
        let c = self.characteristic(ch).await?;
        let op = {
            let writer = DataWriter::new().map_err(failed)?;
            writer.WriteBytes(&value).map_err(failed)?;
            let buffer = writer.DetachBuffer().map_err(failed)?;
            c.WriteValueWithResultAndOptionAsync(&buffer, GattWriteOption::WriteWithResponse)
                .map_err(failed)?
        };
        let r = op.await.map_err(failed)?;
        status(r.Status().map_err(failed)?, "write")
    }

    async fn subscribe(&mut self, ch: Characteristic) -> Result<(), TransportError> {
        let c = self.characteristic(ch).await?;
        let token = {
            let tx = self.events.clone();
            let handler = TypedEventHandler::<GattCharacteristic, GattValueChangedEventArgs>::new(
                move |_, args: Ref<GattValueChangedEventArgs>| {
                    if let Some(a) = args.as_ref()
                        && let Ok(value) = bytes(&a.CharacteristicValue()?)
                    {
                        let _ = tx.send(LinkEvent::Notification { characteristic: ch, value });
                    }
                    Ok(())
                },
            );
            c.ValueChanged(&handler).map_err(failed)?
        };
        self.notify_tokens.push((c.clone(), token));
        let r = c
            .WriteClientCharacteristicConfigurationDescriptorWithResultAsync(
                GattClientCharacteristicConfigurationDescriptorValue::Notify,
            )
            .map_err(failed)?
            .await
            .map_err(failed)?;
        status(r.Status().map_err(failed)?, "subscribe")
    }

    async fn close(mut self) {
        self.release();
    }
}

impl Drop for WinLink {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_refs_round_trip_and_stay_apart_from_bond_ids() {
        let d = address_ref(0x0012_3456_789a);
        assert_eq!(address_of(&d), Some(0x0012_3456_789a));
        assert_eq!(address_of(&DeviceRef::new("BluetoothLE#BluetoothLE00:11-22:33")), None);
        assert_eq!(address_of(&DeviceRef::new("le-public:12")), None);
        assert_eq!(address_of(&DeviceRef::new("le-public:zzzzzzzzzzzz")), None);
    }
}
