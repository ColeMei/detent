//! `detent`: a thin, synchronous client of the agent (ADR 0009). One process per action, human
//! output by default, `--json` for scripts, exit codes = reason codes (`docs/protocol.md`).
//! Starts the agent if it isn't running.

mod output;

use clap::{Parser, Subcommand};
use md_protocol::{AgentLine, Command, Outcome, ReasonCode, Source, SpeakerKey, VolumeChange};
use md_windows::pipe::{self, Client, ClientError};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const CLIENT: &str = concat!("detent-cli/", env!("CARGO_PKG_VERSION"));
/// Exit code when no agent can be reached or started.
const NO_AGENT: u8 = 10;

#[derive(Debug, Parser)]
#[command(name = "detent", version, about = "Detent for Marshall speakers: hardware volume and input")]
struct Cli {
    /// Machine-readable output: the agent's JSON lines.
    #[arg(long, global = true)]
    json: bool,
    /// Target speaker key (default: the speaker picked in the panel or the tray menu).
    #[arg(long, short, global = true)]
    speaker: Option<String>,
    /// Pipe name of the agent (tests and side-by-side runs).
    #[arg(long, global = true, hide = true)]
    pipe: Option<String>,
    /// Print where the time went to stderr (process start, connect + handshake, request).
    #[arg(long, global = true, hide = true)]
    timing: bool,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Show one speaker (reads it first if connected).
    Status {
        /// Show the stored state without reading the speaker.
        #[arg(long)]
        no_refresh: bool,
    },
    /// List all speakers.
    Speakers,
    /// Set the volume: `12` (absolute), `+2` / `-2` (relative).
    Volume {
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Allow an increase above the cap.
        #[arg(long)]
        force: bool,
        /// Resume control first if it was released.
        #[arg(long)]
        resume: bool,
    },
    /// Switch the input: bluetooth (bt), aux, rca, … (verified sources only).
    Source {
        name: String,
        /// Resume control first if it was released.
        #[arg(long)]
        resume: bool,
    },
    /// Hand control to another device until `resume` (or for a while: --for 30m, 1h, 2h30m).
    Release {
        #[arg(long = "for")]
        duration: Option<String>,
    },
    /// Take control back.
    Resume,
    /// Print changes as they happen (Ctrl+C to stop).
    Watch,
    /// Show the panel.
    Open,
    /// Stop the agent, the tray icon and the panel (doesn't start the agent).
    Quit,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(msg)) => {
            eprintln!("error: {msg}");
            ExitCode::from(ReasonCode::Invalid.exit_code() as u8)
        }
        Err(Failure::Agent(code, msg)) => {
            eprintln!("error: {msg}");
            ExitCode::from(code.exit_code() as u8)
        }
        Err(Failure::NoAgent(msg)) => {
            eprintln!("error: {msg}");
            ExitCode::from(NO_AGENT)
        }
    }
}

#[derive(Debug)]
enum Failure {
    Usage(String),
    Agent(ReasonCode, String),
    NoAgent(String),
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Protocol(m) => Failure::Agent(ReasonCode::Protocol, m),
            other => Failure::NoAgent(format!("lost the agent: {other}")),
        }
    }
}

fn run(cli: Cli) -> Result<(), Failure> {
    let speaker =
        cli.speaker.as_deref().map(SpeakerKey::new).transpose().map_err(|e| Failure::Usage(e.to_string()))?;
    let (resume_first, command) = build(cli.command, speaker.clone())?;
    let name = match &cli.pipe {
        Some(p) => pipe::full_name(p),
        None => pipe::default_name().map_err(|e| Failure::NoAgent(format!("pipe name: {e}")))?,
    };
    let started = Instant::now();
    let before_main = md_windows::identity::process_age();
    let mut client = if command == Command::Quit {
        match Client::connect(&name, CLIENT) {
            Ok(c) => c,
            Err(ClientError::NotRunning) => {
                eprintln!("Detent isn't running.");
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
    } else {
        connect_or_start(&name, cli.pipe.as_deref())?
    };
    let connected = Instant::now();

    if resume_first && let Outcome::Error(e) = client.request(Command::Resume { speaker: speaker.clone() })? {
        return Err(Failure::Agent(e.code, e.message));
    }
    let watching = command == Command::Watch;
    let outcome = client.request(command)?;
    if cli.timing {
        // Process start → main is measured from the OS creation time, so it includes loading.
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let launch = before_main.map(|d| format!("{:.0} ms", ms(d))).unwrap_or_else(|| "?".into());
        eprintln!(
            "timing: start->main {launch}, connect+hello {:.1} ms, request {:.1} ms",
            ms(connected - started),
            ms(connected.elapsed()),
        );
    }
    if cli.json {
        // `{"ok":{"speakers":[…]}}` or `{"error":{"code":…,"message":…}}`
        print!("{}", md_protocol::encode(&outcome));
    }
    match outcome {
        Outcome::Error(e) => return Err(Failure::Agent(e.code, e.message)),
        Outcome::Ok(data) if !cli.json => {
            for s in &data.speakers {
                println!("{}", output::snapshot(s));
            }
        }
        Outcome::Ok(_) => {}
    }
    if watching {
        loop {
            if cli.json {
                print!("{}", client.next_raw()?);
            } else if let AgentLine::Event { event } = client.next_line()?
                && let Some(line) = output::event(&event)
            {
                println!("{line}");
            }
        }
    }
    Ok(())
}

/// Maps arguments to one protocol command (plus whether to resume first).
fn build(cmd: Cmd, speaker: Option<SpeakerKey>) -> Result<(bool, Command), Failure> {
    Ok(match cmd {
        Cmd::Status { no_refresh } => (false, Command::Status { speaker, refresh: !no_refresh }),
        Cmd::Speakers => (false, Command::Speakers),
        Cmd::Volume { value, force, resume } => (
            resume,
            Command::Volume {
                speaker,
                change: parse_volume(&value).map_err(Failure::Usage)?,
                force,
                clamp: false,
            },
        ),
        Cmd::Source { name, resume } => {
            let source =
                Source::parse(&name).ok_or_else(|| Failure::Usage(format!("unknown source '{name}'")))?;
            (resume, Command::Source { speaker, source })
        }
        Cmd::Release { duration } => {
            let for_secs = duration
                .map(|d| parse_duration(&d).map(|d| d.as_secs()))
                .transpose()
                .map_err(Failure::Usage)?;
            (false, Command::Release { speaker, for_secs })
        }
        Cmd::Resume => (false, Command::Resume { speaker }),
        Cmd::Watch => (false, Command::Watch),
        Cmd::Open => (false, Command::OpenGui { view: md_protocol::GuiView::Panel }),
        Cmd::Quit => (false, Command::Quit),
    })
}

/// `12` → set, `+2` / `-2` → relative.
fn parse_volume(s: &str) -> Result<VolumeChange, String> {
    let bad = || format!("volume must be a number (12) or a step (+2, -2), not '{s}'");
    match s.as_bytes().first() {
        Some(b'+' | b'-') => s.parse::<i16>().map(VolumeChange::By).map_err(|_| bad()),
        _ => s.parse::<u8>().map(VolumeChange::Set).map_err(|_| bad()),
    }
}

/// `90s`, `30m`, `1h`, `2h30m`, `1d`.
fn parse_duration(s: &str) -> Result<Duration, String> {
    let bad = || format!("duration must look like 30m, 1h or 2h30m, not '{s}'");
    let mut total = 0u64;
    let mut num = String::new();
    for c in s.trim().chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return Err(bad()),
        };
        let n: u64 = num.parse().map_err(|_| bad())?;
        total = total.checked_add(n.checked_mul(unit).ok_or_else(bad)?).ok_or_else(bad)?;
        num.clear();
    }
    if !num.is_empty() || total == 0 {
        return Err(bad());
    }
    Ok(Duration::from_secs(total))
}

/// Connects; if no agent is running, starts `detent-agent` next to this executable and waits
/// for its pipe (ADR 0004).
fn connect_or_start(name: &str, pipe_arg: Option<&str>) -> Result<Client, Failure> {
    match Client::connect(name, CLIENT) {
        Ok(c) => return Ok(c),
        Err(ClientError::NotRunning) => {}
        Err(e) => return Err(e.into()),
    }
    start_agent(pipe_arg)?;
    // The first start of a new build can take over 5 s (the virus scan of a new executable).
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match Client::connect(name, CLIENT) {
            Ok(c) => return Ok(c),
            Err(ClientError::NotRunning) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(ClientError::NotRunning) => {
                return Err(Failure::NoAgent("the agent did not start within 10 s".into()));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn start_agent(pipe_arg: Option<&str>) -> Result<(), Failure> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("detent-agent.exe")))
        .filter(|p| p.exists())
        .ok_or_else(|| {
            Failure::NoAgent("the agent is not running and detent-agent.exe was not found".into())
        })?;
    let mut cmd = std::process::Command::new(exe);
    if let Some(p) = pipe_arg {
        cmd.args(["--pipe", p]);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|e| Failure::NoAgent(format!("could not start the agent: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes() {
        assert_eq!(parse_volume("12"), Ok(VolumeChange::Set(12)));
        assert_eq!(parse_volume("+2"), Ok(VolumeChange::By(2)));
        assert_eq!(parse_volume("-8"), Ok(VolumeChange::By(-8)));
        for bad in ["", "loud", "1.5", "+", "300"] {
            assert!(parse_volume(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("30m"), Ok(Duration::from_secs(1800)));
        assert_eq!(parse_duration("2h30m"), Ok(Duration::from_secs(9000)));
        assert_eq!(parse_duration("1d"), Ok(Duration::from_secs(86_400)));
        for bad in ["", "30", "m", "0m", "1x", "1h30"] {
            assert!(parse_duration(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn commands() {
        let k = SpeakerKey::new("living").unwrap();
        let (resume, cmd) = build(Cmd::Source { name: "BT".into(), resume: true }, Some(k.clone())).unwrap();
        assert!(resume);
        assert_eq!(cmd, Command::Source { speaker: Some(k), source: Source::Bluetooth });
        assert!(matches!(
            build(Cmd::Source { name: "spdif".into(), resume: false }, None),
            Err(Failure::Usage(_))
        ));
        let (_, cmd) = build(Cmd::Release { duration: Some("1h".into()) }, None).unwrap();
        assert_eq!(cmd, Command::Release { speaker: None, for_secs: Some(3600) });
    }
}
