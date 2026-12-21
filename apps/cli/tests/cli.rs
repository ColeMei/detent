//! ADR 0010 layer 4: the CLI binary against a scripted fake agent on a real pipe.

use md_protocol::*;
use md_windows::pipe::{PipeSecurity, create_server};
use std::process::Output;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

type Script = fn(&Command) -> Outcome;

/// Serves one pipe on a background thread; records every command it receives.
struct FakeAgent {
    pipe: String,
    seen: Arc<Mutex<Vec<Command>>>,
}

impl FakeAgent {
    fn start(script: Script, protocol: u32) -> FakeAgent {
        static N: AtomicU32 = AtomicU32::new(0);
        let pipe = format!(r"\\.\pipe\md-cli-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let seen = Arc::new(Mutex::new(vec![]));
        let (name, log) = (pipe.clone(), seen.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let mut security = PipeSecurity::current_user().unwrap();
                let mut server = create_server(&name, true, &mut security).unwrap();
                ready_tx.send(()).unwrap();
                loop {
                    server.connect().await.unwrap();
                    let conn = server;
                    server = create_server(&name, false, &mut security).unwrap();
                    let log = log.clone();
                    tokio::spawn(async move {
                        let (r, mut w) = tokio::io::split(conn);
                        let mut lines = BufReader::new(r).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let reply = match decode::<ClientLine>(&line).unwrap() {
                                ClientLine::Hello { .. } => {
                                    AgentLine::Hello { protocol, agent: "fake/0".into() }
                                }
                                ClientLine::Request { id, command } => {
                                    log.lock().unwrap().push(command.clone());
                                    AgentLine::Reply { id, outcome: script(&command) }
                                }
                            };
                            w.write_all(encode(&reply).as_bytes()).await.unwrap();
                        }
                    });
                }
            });
        });
        ready_rx.recv().unwrap();
        FakeAgent { pipe, seen }
    }

    fn run(&self, args: &[&str]) -> Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_detent"))
            .args(["--pipe", &self.pipe])
            .args(args)
            .output()
            .unwrap()
    }

    fn seen(&self) -> Vec<Command> {
        self.seen.lock().unwrap().clone()
    }
}

fn living(volume: u8) -> SpeakerSnapshot {
    let v = |value| Value { value, origin: Origin::Read, age_ms: 10, pending: false, live: true };
    SpeakerSnapshot {
        key: SpeakerKey::new("living").unwrap(),
        name: "Living room".into(),
        model: Some("Woburn III".into()),
        firmware: Some("8.2.4".into()),
        link: Link { state: LinkState::Held, reason: None, since_ms: 1000, resume_in_secs: None },
        volume: Some(v(volume)),
        volume_max: Some(31),
        volume_limit: None,
        source: Some(Value {
            value: Source::Aux,
            origin: Origin::Read,
            age_ms: 10,
            pending: false,
            live: true,
        }),
        sources: vec![Source::Bluetooth, Source::Aux, Source::Rca],
    }
}

fn ok_living(_: &Command) -> Outcome {
    Outcome::Ok(Data::speakers(vec![living(9)]))
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn human_and_json_output() {
    let agent = FakeAgent::start(ok_living, 1);
    let o = agent.run(&["status"]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(stdout(&o).trim(), "Living room (Woburn III) [living]: vol 9/31, AUX, held");
    let o = agent.run(&["status", "--json"]);
    let parsed: Outcome = decode(stdout(&o).trim()).unwrap();
    assert_eq!(parsed, ok_living(&Command::Speakers));
    assert_eq!(
        agent.seen()[0],
        Command::Status { speaker: None, refresh: true },
        "CLI status reads the speaker"
    );
}

#[test]
fn arguments_map_to_commands() {
    let agent = FakeAgent::start(ok_living, 1);
    for args in [
        &["volume", "-2"][..],
        &["volume", "12", "--speaker", "living", "--force"],
        &["source", "bt", "--resume"],
        &["release", "--for", "1h"],
        &["resume", "-s", "living"],
        &["status", "--no-refresh"],
        &["speakers"],
    ] {
        assert_eq!(agent.run(args).status.code(), Some(0), "{args:?}");
    }
    let k = || Some(SpeakerKey::new("living").unwrap());
    assert_eq!(
        agent.seen(),
        vec![
            Command::Volume { speaker: None, change: VolumeChange::By(-2), force: false, clamp: false },
            Command::Volume { speaker: k(), change: VolumeChange::Set(12), force: true, clamp: false },
            Command::Resume { speaker: None },
            Command::Source { speaker: None, source: Source::Bluetooth },
            Command::Release { speaker: None, for_secs: Some(3600) },
            Command::Resume { speaker: k() },
            Command::Status { speaker: None, refresh: false },
            Command::Speakers,
        ]
    );
}

#[test]
fn reason_codes_become_exit_codes() {
    fn refuse(c: &Command) -> Outcome {
        let code = match c {
            Command::Volume { change: VolumeChange::By(d), .. } if *d > 6 => ReasonCode::Capped,
            Command::Volume { .. } => ReasonCode::Released,
            Command::Source { .. } => ReasonCode::InUse,
            _ => ReasonCode::Unreachable,
        };
        Outcome::Error(ErrorBody::new(code, "nope"))
    }
    let agent = FakeAgent::start(refuse, 1);
    for (args, code) in
        [(&["volume", "+9"][..], 7), (&["volume", "+1"], 3), (&["source", "aux"], 4), (&["status"], 5)]
    {
        let o = agent.run(args);
        assert_eq!(o.status.code(), Some(code), "{args:?}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("error: nope"));
    }
    let o = agent.run(&["source", "aux", "--json"]);
    assert!(stdout(&o).contains(r#"{"error":{"code":"in_use","message":"nope"}}"#));
}

#[test]
fn usage_errors_never_reach_the_agent() {
    let agent = FakeAgent::start(ok_living, 1);
    for args in [
        &["volume", "loud"][..],
        &["source", "spdif"],
        &["release", "--for", "soon"],
        &["status", "-s", "Living Room"],
    ] {
        assert_eq!(agent.run(args).status.code(), Some(2), "{args:?}");
    }
    assert_eq!(agent.run(&["frobnicate"]).status.code(), Some(2), "clap usage error");
    assert!(agent.seen().is_empty());
}

#[test]
fn protocol_mismatch_exits_9() {
    let agent = FakeAgent::start(ok_living, 2);
    assert_eq!(agent.run(&["status"]).status.code(), Some(9));
}
