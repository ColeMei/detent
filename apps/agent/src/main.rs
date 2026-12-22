//! The per-user agent (ADR 0004): the only Bluetooth owner, serving the local protocol
//! (`docs/protocol.md`) on a current-user named pipe, with an optional tray icon (ADR 0011).
//!
//! Transports: `windows` (WinRT Bluetooth LE, speakers from `devices.toml`; the default) or
//! `sim` (the behavioural simulator, for development without hardware).

mod config;
mod gui;
mod ipc;
mod log;
mod manage;
mod platform;

use anyhow::Context;
use clap::{Parser, ValueEnum};
use config::{Devices, Preferences, PreferencesFile, RuntimeState};
use md_core::service::CommandService;
use md_core::speaker::{Policy, SpeakerConfig};
use md_protocol::SpeakerKey;
use md_sim::{SimConfig, SimWorld};
use md_windows::pipe::{self, PipeSecurity, ServerError};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use tracing::{error, info, warn};

#[derive(Debug, Parser)]
#[command(name = "detent-agent", version, about = "Detent agent: owns the speaker control link")]
struct Args {
    #[command(subcommand)]
    action: Option<Action>,
    /// Folder with preferences.toml, devices.toml and state.toml
    /// (default: %LOCALAPPDATA%\detent). The simulator uses none unless given.
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    /// Pipe name (default: the per-user agent pipe). For tests and side-by-side runs.
    #[arg(long)]
    pipe: Option<String>,
    /// Device transport: `windows` (Bluetooth LE) or `sim` (behavioural Woburn III simulator).
    #[arg(long, value_enum, default_value_t = TransportKind::Windows)]
    transport: TransportKind,
    /// Number of simulated speakers (keys: living, desk (an Acton II), kitchen, …).
    #[arg(long, default_value_t = 1)]
    sim_speakers: usize,
    /// Simulator timing: `real` (measured Phase 1 latencies) or `fast` (tests, demos).
    #[arg(long, value_enum, default_value_t = SimTiming::Real)]
    sim_timing: SimTiming,
    /// Tray icon: `auto` (on with the Windows transport), `on` or `off` (headless).
    #[arg(long, value_enum, default_value_t = TrayMode::Auto)]
    tray: TrayMode,
    /// GUI executable for `open_gui` / tray clicks (default: detent-gui.exe next to the agent).
    #[arg(long)]
    gui: Option<PathBuf>,
    /// Log filter (tracing syntax), e.g. `info`, `debug`, `md_core=debug`.
    #[arg(long, default_value = "info", global = true)]
    log: String,
    /// Diagnostic log file (default with the Windows transport: logs\agent.log in the config
    /// folder; the simulator logs to stderr only unless given).
    #[arg(long)]
    log_file: Option<PathBuf>,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// List LE devices paired with Windows (names only; read-only).
    Paired,
    /// Add an already-paired or nearby Gen II speaker (guided). Never pairs, never touches the
    /// Classic identity.
    Add,
    /// Bind an already-paired speaker to a key in devices.toml (scriptable form of `add`).
    Bind {
        /// Speaker key, e.g. `living`.
        key: String,
        /// Part of the Windows device name, e.g. "WOBURN III".
        #[arg(long)]
        name: String,
    },
    /// Forget a speaker binding. The Windows pairing stays as it is.
    Remove { key: String },
    /// Diagnostics: repeated advert scans for one speaker (read-only, never connects).
    Scan {
        /// Advertised name (default: the first bound speaker's Windows name).
        #[arg(long)]
        name: Option<String>,
        /// Number of scans.
        #[arg(long, default_value_t = 5)]
        repeat: u32,
        /// Length of each scan in seconds.
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        /// Label printed with the summary, e.g. the condition under test.
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Start the agent at sign-in: `on`, `off`, or show the current setting.
    Autostart {
        #[arg(value_enum)]
        set: Option<Switch>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum TransportKind {
    Windows,
    Sim,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SimTiming {
    Real,
    Fast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum TrayMode {
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Switch {
    On,
    Off,
}

const SIM_KEYS: [&str; 4] = ["living", "desk", "kitchen", "studio"];

fn main() -> ExitCode {
    let args = Args::parse();
    let log_file = match (&args.action, &args.log_file, args.transport) {
        (None, Some(f), _) => Some(f.clone()),
        (None, None, TransportKind::Windows) => {
            config::dir(args.config_dir.as_deref()).ok().map(|d| d.join("logs").join("agent.log"))
        }
        _ => None,
    };
    init_logging(&args.log, log_file.as_deref());
    md_windows::ble::init_winrt();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    let result = match &args.action {
        Some(Action::Paired) => runtime.block_on(paired()),
        Some(Action::Add) => runtime.block_on(add(&args)),
        Some(Action::Bind { key, name }) => runtime.block_on(bind(&args, key, name)),
        Some(Action::Remove { key }) => remove(&args, key),
        Some(Action::Autostart { set }) => autostart(&args, *set),
        Some(Action::Scan { name, repeat, seconds, label }) => {
            runtime.block_on(scan(&args, name.clone(), *repeat, *seconds, label))
        }
        None => runtime.block_on(run(args)),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn init_logging(filter: &str, file: Option<&Path>) {
    use tracing_subscriber::prelude::*;
    let file = file.and_then(|p| match log::RotatingFile::open(p) {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("log file {}: {e}", p.display());
            None
        }
    });
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::new(filter))
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_target(false))
        .with(file.map(|f| {
            tracing_subscriber::fmt::layer()
                .with_writer(std::sync::Mutex::new(f))
                .with_ansi(false)
                .with_target(false)
        }))
        .init();
}

/// Everything the agent loads at start.
struct Setup {
    service: CommandService,
    /// Where config and runtime state live (`None`: simulator without a config folder).
    state_dir: Option<PathBuf>,
    state: RuntimeState,
    catalog: manage::Catalog,
    prefs: Preferences,
    devices: Devices,
}

async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let name = match &args.pipe {
        Some(n) => pipe::full_name(n),
        None => pipe::default_name().context("per-user pipe name")?,
    };
    let mut security = PipeSecurity::current_user().context("pipe security")?;
    // Single instance: the first pipe instance is created exclusively.
    let first = match pipe::create_server(&name, true, &mut security) {
        Ok(server) => server,
        Err(ServerError::AlreadyRunning) => {
            info!("another agent is already running for this user; exiting");
            return Ok(ExitCode::SUCCESS);
        }
        Err(ServerError::Io(e)) => return Err(e).context("creating the agent pipe"),
    };

    let setup = match args.transport {
        TransportKind::Sim => start_sim(&args)?,
        TransportKind::Windows => start_windows(&args)?,
    };
    let service = Arc::new(setup.service);
    let gui = gui::Gui::new(gui_exe(&args), args.pipe.clone());
    // The sign-in entry follows `autostart` only for the real agent, never for tests.
    let real = args.transport == TransportKind::Windows && args.config_dir.is_none();
    let tray_prefs = setup.prefs.clone();
    let manager = manage::Manager::new(
        service.clone(),
        setup.catalog,
        setup.state_dir.clone(),
        real,
        setup.prefs,
        setup.devices,
    );
    info!(transport = ?args.transport, speakers = service.store().all().len(), "agent ready");

    let persist =
        setup.state_dir.map(|dir| platform::persist_state(service.store().clone(), dir, setup.state));
    let tray_on = match args.tray {
        TrayMode::On => true,
        TrayMode::Off => false,
        TrayMode::Auto => args.transport == TransportKind::Windows,
    };
    let (quit_tx, mut quit_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let tray = if tray_on {
        match platform::start_tray(
            service.clone(),
            manager.clone(),
            gui.clone(),
            &tray_prefs,
            quit_tx.clone(),
        ) {
            Ok(t) => Some(t),
            Err(e) => {
                warn!("tray icon unavailable, running headless: {e}");
                None
            }
        }
    } else {
        None
    };

    tokio::select! {
        r = ipc::serve(first, name, security, service.clone(), gui.clone(), manager, quit_tx) => r?,
        _ = tokio::signal::ctrl_c() => info!("stopping"),
        _ = quit_rx.recv() => info!("quit requested"),
    }
    // Stop recording state first: shutdown marks every link released, which isn't a user pause.
    if let Some(p) = persist {
        p.abort();
    }
    if let Some(t) = tray {
        t.close();
    }
    service.shutdown().await; // closes every link so the slots free
    Ok(ExitCode::SUCCESS)
}

fn gui_exe(args: &Args) -> Option<PathBuf> {
    args.gui.clone().or_else(|| {
        let p = std::env::current_exe().ok()?.parent()?.join("detent-gui.exe");
        p.exists().then_some(p)
    })
}

/// Speaker configs from preferences + state for the given keys and devices.
fn speakers(
    entries: Vec<(SpeakerKey, md_core::DeviceRef)>,
    prefs: &Preferences,
    state: &RuntimeState,
) -> Vec<SpeakerConfig> {
    let now = config::now_unix();
    entries
        .into_iter()
        .map(|(key, device)| {
            let (released, release_for) = state.start(&key, now);
            SpeakerConfig {
                name: prefs.name(&key),
                limit: prefs.limit(&key),
                key,
                device,
                released,
                release_for,
            }
        })
        .collect()
}

/// Preferences and state, or defaults with an error in the log: a bad hand edit must not stop
/// an agent that starts at sign-in.
fn load_soft(dir: &Path) -> (Preferences, RuntimeState) {
    let prefs = Preferences::load(dir).unwrap_or_else(|e| {
        error!("{e:#}; using default preferences");
        Preferences::default()
    });
    let state = RuntimeState::load(dir).unwrap_or_else(|e| {
        error!("{e:#}; starting without saved state");
        RuntimeState::default()
    });
    (prefs, state)
}

fn start_sim(args: &Args) -> anyhow::Result<Setup> {
    anyhow::ensure!((1..=SIM_KEYS.len()).contains(&args.sim_speakers), "--sim-speakers must be 1 to 4");
    let (mut prefs, state) = match &args.config_dir {
        Some(d) => load_soft(d),
        None => (Preferences::default(), RuntimeState::default()),
    };
    let world = SimWorld::new();
    // `desk` is an Acton II (Gen II), the rest Woburn IIIs.
    let base = |k: &str| {
        let cfg = if k == "desk" { SimConfig::acton_ii() } else { SimConfig::woburn_iii() };
        match args.sim_timing {
            SimTiming::Real => cfg,
            SimTiming::Fast => cfg.fast(),
        }
    };
    // Every simulated speaker exists; the first `--sim-speakers` are added, the rest can be
    // added through `paired` / `add`.
    let mut all = SIM_KEYS.iter().map(|k| Ok((SpeakerKey::new(*k)?, world.add(k, base(k)))));
    let entries = all.by_ref().take(args.sim_speakers).collect::<anyhow::Result<Vec<_>>>()?;
    let rest = all.map(|r| r.map(|(k, d)| (k.to_string(), d))).collect::<anyhow::Result<Vec<_>>>()?;
    let configs = speakers(entries, &prefs, &state);
    let policy = Policy { volume_cap: prefs.volume_cap, ..Policy::default() };
    let keys: Vec<_> = configs.iter().map(|c| c.key.clone()).collect();
    platform::keep_one_picked(&mut prefs, &keys);
    let default = prefs.default_speaker.clone();
    Ok(Setup {
        service: CommandService::start(Arc::new(world.transport()), configs, default, policy),
        state_dir: args.config_dir.clone(),
        state,
        catalog: manage::Catalog::Sim(rest),
        prefs,
        devices: Devices::default(),
    })
}

fn start_windows(args: &Args) -> anyhow::Result<Setup> {
    let dir = config::dir(args.config_dir.as_deref())?;
    let devices = Devices::load(&dir)?;
    let entries = devices.entries()?;
    let (mut prefs, state) = load_soft(&dir);
    if entries.is_empty() {
        warn!("no speakers bound yet; run `detent-agent add`");
    }
    if args.config_dir.is_none() {
        let command = std::env::current_exe().map(|exe| md_windows::autostart::command_line(&exe));
        match command.as_ref().map(|c| md_windows::autostart::migrate_legacy(c)) {
            Ok(Ok(true)) => info!("autostart moved to the new name"),
            Ok(Ok(false)) => {}
            Ok(Err(e)) => warn!("autostart migration failed: {e}"),
            Err(e) => warn!("autostart migration failed: {e}"),
        }
        // Autostart on, but for another copy or the older windowed command: point it here.
        // Release builds only, so a debug run never takes the sign-in entry.
        if prefs.autostart
            && !cfg!(debug_assertions)
            && let Ok(want) = &command
        {
            match md_windows::autostart::current() {
                Ok(Some(c)) if c != *want => match md_windows::autostart::enable(want) {
                    Ok(()) => info!("autostart now starts this copy"),
                    Err(e) => warn!("updating autostart failed: {e}"),
                },
                Ok(_) => {}
                Err(e) => warn!("reading autostart failed: {e}"),
            }
        }
    }
    let transport =
        md_windows::ble::WinTransport::new(entries.iter().filter_map(|(_, e)| {
            e.windows_name.clone().map(|n| (md_core::DeviceRef::new(e.device.clone()), n))
        }));
    let configs = speakers(
        entries.into_iter().map(|(k, e)| (k, md_core::DeviceRef::new(e.device))).collect(),
        &prefs,
        &state,
    );
    let policy = Policy { volume_cap: prefs.volume_cap, ..Policy::default() };
    let keys: Vec<_> = configs.iter().map(|c| c.key.clone()).collect();
    platform::keep_one_picked(&mut prefs, &keys);
    let default = prefs.default_speaker.clone();
    Ok(Setup {
        service: CommandService::start(Arc::new(transport.clone()), configs, default, policy),
        state_dir: Some(dir),
        state,
        catalog: manage::Catalog::Windows(transport),
        prefs,
        devices,
    })
}

// ---------------------------------------------------------------------------------------------
// Subcommands (run by the user in a terminal; the running agent picks changes up on restart)

async fn paired() -> anyhow::Result<ExitCode> {
    let devices = md_windows::ble::paired_le_devices().await.map_err(|e| anyhow::anyhow!("{e}"))?;
    for d in &devices {
        println!("{}", d.name);
    }
    if devices.is_empty() {
        println!("(no paired LE devices)");
    }
    Ok(ExitCode::SUCCESS)
}

const RESTART_HINT: &str = "Restart the agent to use it: tray icon > Quit Detent, then run `detent status`.";

async fn add(args: &Args) -> anyhow::Result<ExitCode> {
    let dir = config::dir(args.config_dir.as_deref())?;
    let mut devices = Devices::load(&dir)?;
    let mut candidates: Vec<md_windows::ble::PairedDevice> =
        md_windows::ble::paired_le_devices().await.map_err(|e| anyhow::anyhow!("{e}"))?;
    // Gen II speakers need no pairing: offer the ones advertising nearby.
    candidates.extend(
        md_windows::ble::nearby_gen2(std::time::Duration::from_secs(10))
            .await
            .into_iter()
            .map(|d| md_windows::ble::PairedDevice { name: d.name, device: d.device }),
    );
    candidates.retain(|d| devices.is_bound(d.device.expose()).is_none());
    candidates.sort_by_key(|d| !platform::looks_like_marshall(&d.name));
    if candidates.is_empty() {
        println!("No unbound paired LE devices or nearby speakers.");
        println!("{}", platform::PAIRING_HINT);
        return Ok(ExitCode::SUCCESS);
    }
    println!("Paired LE devices and nearby speakers not yet added (Marshall-looking names first):");
    for (i, d) in candidates.iter().enumerate() {
        println!("  {}. {}", i + 1, d.name);
    }
    println!("Not listed? {}", platform::PAIRING_HINT);
    let choice = prompt("Number to add (Enter to cancel): ")?;
    let Some(found) =
        choice.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| candidates.get(i))
    else {
        println!("Nothing added.");
        return Ok(ExitCode::SUCCESS);
    };
    let suggested = platform::suggest_key(&found.name);
    let key = match prompt(&format!("Key [{suggested}]: "))? {
        k if k.is_empty() => suggested,
        k => k,
    };
    let key = SpeakerKey::new(&key).context("keys use a-z, 0-9 and -, up to 32 characters")?;
    anyhow::ensure!(!devices.speakers.contains_key(key.as_str()), "the key {key} is already used");
    let friendly = prompt("Friendly name (Enter to use the model name): ")?;
    devices.bind(
        &key,
        config::DeviceEntry {
            device: found.device.expose().to_string(),
            windows_name: Some(found.name.clone()),
        },
    );
    devices.save(&dir)?;
    if !friendly.is_empty() {
        let mut prefs = Preferences::load(&dir)?;
        prefs.speakers.entry(key.clone()).or_default().name = Some(friendly);
        prefs.save(&dir)?;
    }
    println!("Added {key} ({}). {RESTART_HINT}", found.name);
    Ok(ExitCode::SUCCESS)
}

fn prompt(text: &str) -> anyhow::Result<String> {
    print!("{text}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

async fn bind(args: &Args, key: &str, name: &str) -> anyhow::Result<ExitCode> {
    let key = SpeakerKey::new(key)?;
    let needle = name.to_lowercase();
    let matches: Vec<_> = md_windows::ble::paired_le_devices()
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .into_iter()
        .filter(|d| d.name.to_lowercase().contains(&needle))
        .collect();
    let [found] = matches.as_slice() else {
        let names: Vec<_> = matches.iter().map(|d| d.name.as_str()).collect();
        anyhow::bail!(
            "expected exactly one paired LE device matching {name:?}, found {}: {names:?}",
            matches.len()
        );
    };
    let dir = config::dir(args.config_dir.as_deref())?;
    let mut devices = Devices::load(&dir)?;
    devices.bind(
        &key,
        config::DeviceEntry {
            device: found.device.expose().to_string(),
            windows_name: Some(found.name.clone()),
        },
    );
    devices.save(&dir)?;
    println!("bound {key} -> {} (in {}). {RESTART_HINT}", found.name, dir.join("devices.toml").display());
    Ok(ExitCode::SUCCESS)
}

fn remove(args: &Args, key: &str) -> anyhow::Result<ExitCode> {
    let key = SpeakerKey::new(key)?;
    let dir = config::dir(args.config_dir.as_deref())?;
    let mut devices = Devices::load(&dir)?;
    if devices.remove(&key) {
        devices.save(&dir)?;
        println!("Removed {key}. The Windows pairing is unchanged. {RESTART_HINT}");
    } else {
        println!("No speaker {key}.");
    }
    Ok(ExitCode::SUCCESS)
}

fn autostart(args: &Args, set: Option<Switch>) -> anyhow::Result<ExitCode> {
    use md_windows::autostart as reg;
    let dir = config::dir(args.config_dir.as_deref())?;
    let mut prefs = Preferences::load(&dir)?;
    let exe = std::env::current_exe().context("agent path")?;
    let want = reg::command_line(&exe);
    match set {
        Some(Switch::On) => {
            reg::enable(&want).context("writing the sign-in entry")?;
            prefs.autostart = true;
            prefs.save(&dir)?;
            println!("The agent will start at sign-in ({want}).");
        }
        Some(Switch::Off) => {
            reg::disable().context("removing the sign-in entry")?;
            prefs.autostart = false;
            prefs.save(&dir)?;
            println!("The agent will no longer start at sign-in.");
        }
        None => {
            let current = reg::current().context("reading the sign-in entry")?;
            let state = match (&current, prefs.autostart) {
                (Some(c), true) if *c == want => "on".to_string(),
                (None, false) => "off".to_string(),
                (Some(c), _) if *c != want => format!("on, but for another path: {c}"),
                (Some(_), false) => "on in Windows, off in preferences (run `autostart on` or `off`)".into(),
                (None, true) => "off in Windows, on in preferences (run `autostart on` or `off`)".into(),
                _ => "unknown".into(),
            };
            println!("Start at sign-in: {state}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn scan(
    args: &Args,
    name: Option<String>,
    repeat: u32,
    seconds: u64,
    label: &str,
) -> anyhow::Result<ExitCode> {
    use md_core::rules::{Presence, diagnose};
    use md_core::transport::Sighting;
    let name = match name {
        Some(n) => n,
        None => {
            let dir = config::dir(args.config_dir.as_deref())?;
            Devices::load(&dir)?
                .entries()?
                .into_iter()
                .find_map(|(_, e)| e.windows_name)
                .context("no bound speaker; pass --name")?
        }
    };
    let window = std::time::Duration::from_secs(seconds);
    let ms = |v: Option<u64>| v.map_or("-".to_string(), |v| format!("{v} ms"));
    let rssi = |v: Option<(i16, i16)>| v.map_or("-".to_string(), |(a, b)| format!("{a}..{b}"));
    let mut tally: std::collections::BTreeMap<String, u32> = Default::default();
    println!("scan '{name}' {label}: {repeat} x {seconds} s");
    for i in 1..=repeat {
        let Some(r) = md_windows::ble::observe(&name, window).await else {
            println!("#{i} no scan possible (Bluetooth off?)");
            continue;
        };
        // What the agent's rule concludes from this scan (full window, no early stop).
        let rule = diagnose(
            Some(Sighting {
                control: r.control_packets,
                companion: r.companion_packets,
                ambiguous: r.companion_advertisers > 1,
                listened: window,
            }),
            false,
        );
        let rule = match rule {
            Presence::Available => "available",
            Presence::InUse => "in_use",
            Presence::NotSeen => "not_seen",
            Presence::Unknown => "unknown",
        };
        *tally.entry(rule.to_string()).or_default() += 1;
        println!(
            "#{i} control {} pkt first {} rssi {} | fastpair {} pkt first {} rssi {} ({} adv) | unnamed control {} fastpair {} | rule: {rule}",
            r.control_packets,
            ms(r.first_control_ms),
            rssi(r.control_rssi),
            r.companion_packets,
            ms(r.first_companion_ms),
            rssi(r.companion_rssi),
            r.companion_advertisers,
            r.unnamed_control,
            r.unnamed_companion,
        );
    }
    println!("summary {label}: {tally:?}");
    Ok(ExitCode::SUCCESS)
}
