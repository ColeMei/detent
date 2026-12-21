//! IPC server (ADR 0005): translates protocol lines into command-service calls and forwards
//! events. Holds no logic of its own.

use crate::gui::Gui;
use crate::manage::Manager;
use md_core::service::CommandService;
use md_protocol::{
    AgentLine, ClientLine, Command, Data, ErrorBody, Event, MAX_LINE, Outcome, PROTOCOL_VERSION, ReasonCode,
};
use md_windows::pipe::{self, PipeSecurity};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::broadcast;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info, warn};

const AGENT: &str = concat!("detent-agent/", env!("CARGO_PKG_VERSION"));

/// Accept loop: one task per connection; a new instance is created before each hand-off so a
/// client can always connect.
pub async fn serve(
    mut server: NamedPipeServer,
    name: String,
    mut security: PipeSecurity,
    service: Arc<CommandService>,
    gui: Arc<Gui>,
    manager: Arc<Manager>,
    quit: UnboundedSender<()>,
) -> anyhow::Result<()> {
    loop {
        server.connect().await?;
        let connected = server;
        server = pipe::create_server(&name, false, &mut security)?;
        let (service, gui, manager, quit) = (service.clone(), gui.clone(), manager.clone(), quit.clone());
        tokio::spawn(async move {
            if let Err(e) = connection(connected, service, gui, manager, quit).await {
                debug!("connection ended: {e}");
            }
        });
    }
}

async fn connection(
    pipe: NamedPipeServer,
    service: Arc<CommandService>,
    gui: Arc<Gui>,
    manager: Arc<Manager>,
    quit: UnboundedSender<()>,
) -> std::io::Result<()> {
    let (read, mut write) = tokio::io::split(pipe);
    let mut reader = BufReader::new(read);

    // Handshake.
    let Some(first) = read_line(&mut reader).await? else { return Ok(()) };
    match md_protocol::decode::<ClientLine>(&first) {
        Ok(ClientLine::Hello { protocol, client }) if protocol == PROTOCOL_VERSION => {
            debug!(%client, "client connected");
            send(&mut write, &AgentLine::Hello { protocol: PROTOCOL_VERSION, agent: AGENT.into() }).await?;
        }
        Ok(ClientLine::Hello { protocol, .. }) => {
            let msg = format!("unsupported protocol {protocol}; this agent speaks {PROTOCOL_VERSION}");
            return fatal(&mut write, msg).await;
        }
        _ => return fatal(&mut write, "the first line must be hello".into()).await,
    }

    let mut events: Option<broadcast::Receiver<Event>> = None;
    let mut ui_events: Option<broadcast::Receiver<Event>> = None;
    loop {
        tokio::select! {
            line = read_line(&mut reader) => {
                let line = match line {
                    Ok(Some(line)) => line,
                    Ok(None) => return Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return fatal(&mut write, e.to_string()).await,
                    Err(e) => return Err(e),
                };
                match md_protocol::decode::<ClientLine>(&line) {
                    Ok(ClientLine::Request { id, command }) => {
                        if command == Command::Watch && events.is_none() {
                            events = Some(service.store().subscribe()); // before the reply: miss nothing
                            ui_events = Some(gui.subscribe());
                        }
                        let (op, t0) = (command.name(), std::time::Instant::now());
                        let result = execute(command, &service, &gui, &manager).await;
                        let outcome = match result {
                            Ok(data) => Outcome::Ok(data),
                            Err(e) => Outcome::Error(e),
                        };
                        let execute_ms = t0.elapsed().as_millis();
                        send(&mut write, &AgentLine::Reply { id, outcome: outcome.clone() }).await?;
                        if op == "quit" {
                            let _ = quit.send(());
                        }
                        // Agent-side request time: parse → command service → reply written.
                        // The speaker task logs its own breakdown ("command timing").
                        let code = match &outcome { Outcome::Ok(_) => "ok", Outcome::Error(e) => e.code.name() };
                        let total_ms = t0.elapsed().as_millis();
                        if matches!(op, "status" | "speakers" | "watch") {
                            debug!(op, execute_ms, total_ms, outcome = code, "request");
                        } else {
                            info!(op, execute_ms, total_ms, outcome = code, "request");
                        }
                    }
                    Ok(ClientLine::Hello { .. }) => {
                        let error = ErrorBody::new(ReasonCode::Protocol, "hello was already exchanged");
                        send(&mut write, &AgentLine::Error { error }).await?;
                    }
                    Err(e) => match request_id(&line) {
                        // Valid framing, unknown or malformed command: answer it, keep the connection.
                        Some(id) => {
                            let error = ErrorBody::new(ReasonCode::Invalid, format!("unknown or malformed command ({})", e.message));
                            send(&mut write, &AgentLine::Reply { id, outcome: Outcome::Error(error) }).await?;
                        }
                        None => return fatal(&mut write, e.message).await,
                    },
                }
            }
            ev = next_event(&mut events) => match ev {
                Ok(event) => send(&mut write, &AgentLine::Event { event }).await?,
                Err(broadcast::error::RecvError::Lagged(n)) => warn!("watcher lagged; {n} events skipped"),
                Err(broadcast::error::RecvError::Closed) => events = None,
            },
            ev = next_event(&mut ui_events) => match ev {
                Ok(event) => send(&mut write, &AgentLine::Event { event }).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => ui_events = None,
            },
        }
    }
}

/// Agent-level commands (GUI, speaker management, preferences) here; the rest go to the
/// command service.
async fn execute(
    command: Command,
    service: &CommandService,
    gui: &Arc<Gui>,
    manager: &Manager,
) -> Result<Data, ErrorBody> {
    match command {
        Command::OpenGui { view } => gui
            .open(view)
            .map(|()| Data::speakers(service.store().all()))
            .map_err(|m| ErrorBody::new(ReasonCode::Unsupported, m)),
        Command::Paired => Ok(Data { paired: Some(manager.paired().await?), ..Data::default() }),
        Command::Pair => Ok(Data { paired: Some(vec![manager.pair().await?]), ..Data::default() }),
        Command::PairCancel => {
            manager.pair_cancel();
            Ok(Data::default())
        }
        Command::Add { device, name } => manager.add(&device, name).await.map(|s| Data::speakers(vec![s])),
        Command::Forget { speaker } => {
            manager.forget(&speaker).await.map(|()| Data::speakers(service.store().all()))
        }
        Command::Preferences => {
            Ok(Data { preferences: Some(manager.preferences().await), ..Data::default() })
        }
        Command::Quit => Ok(Data::default()),
        Command::SetPreferences { preferences } => manager
            .set_preferences(preferences)
            .await
            .map(|p| Data { preferences: Some(p), ..Data::default() }),
        other => service.execute(other).await,
    }
}

/// The `id` of a request line that didn't parse fully.
fn request_id(line: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    (v.get("op")?.as_str()? == "request").then(|| v.get("id")?.as_u64())?
}

async fn next_event(
    events: &mut Option<broadcast::Receiver<Event>>,
) -> Result<Event, broadcast::error::RecvError> {
    match events {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// One line, at most [`MAX_LINE`] bytes. `None` at end of stream.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = reader.take(MAX_LINE as u64 + 2).read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if !buf.ends_with(b"\n") && buf.len() > MAX_LINE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long"));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "line is not UTF-8"))
}

async fn send<W: tokio::io::AsyncWrite + Unpin>(write: &mut W, line: &AgentLine) -> std::io::Result<()> {
    write.write_all(md_protocol::encode(line).as_bytes()).await?;
    write.flush().await
}

async fn fatal<W: tokio::io::AsyncWrite + Unpin>(write: &mut W, message: String) -> std::io::Result<()> {
    let error = ErrorBody::new(ReasonCode::Protocol, message);
    send(write, &AgentLine::Error { error }).await
}
