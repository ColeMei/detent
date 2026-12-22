//! End to end: the real agent binary (fast simulator) over a real per-test pipe.

use md_protocol::{
    AgentLine, ClientLine, Command, Event, LinkState, Outcome, ReasonCode, Source, VolumeChange,
};
use md_windows::pipe::{Client, ClientError};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

struct Agent {
    child: Child,
    pipe: String,
}

impl Agent {
    fn start(extra: &[&str]) -> Agent {
        Self::start_with(extra, &[])
    }

    fn start_with(extra: &[&str], env: &[(&str, &str)]) -> Agent {
        static N: AtomicU32 = AtomicU32::new(0);
        let pipe = format!(r"\\.\pipe\md-e2e-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_detent-agent"))
            .args(["--pipe", &pipe, "--transport", "sim", "--sim-timing", "fast", "--log", "warn"])
            .args(extra)
            .envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let agent = Agent { child, pipe };
        let until = Instant::now() + Duration::from_secs(10);
        while let Err(ClientError::NotRunning) = Client::connect(&agent.pipe, "probe") {
            assert!(Instant::now() < until, "agent did not come up");
            std::thread::sleep(Duration::from_millis(20));
        }
        agent
    }

    fn client(&self) -> Client {
        Client::connect(&self.pipe, "e2e").unwrap()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ok(outcome: Outcome) -> md_protocol::Data {
    match outcome {
        Outcome::Ok(d) => d,
        Outcome::Error(e) => panic!("{e:?}"),
    }
}

fn wait_held(c: &mut Client) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let d = ok(c.request(Command::Speakers).unwrap());
        if d.speakers.iter().all(|s| s.link.state == LinkState::Held) {
            return;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn commands_round_trip() {
    let agent = Agent::start(&[]);
    let mut c = agent.client();
    assert!(c.agent.starts_with("detent-agent/"));
    wait_held(&mut c);
    let d = ok(c
        .request(Command::Volume { speaker: None, change: VolumeChange::By(2), force: false, clamp: false })
        .unwrap());
    assert_eq!(d.speakers[0].volume.as_ref().unwrap().value, 11);
    let d = ok(c.request(Command::Source { speaker: None, source: Source::Rca }).unwrap());
    assert_eq!(d.speakers[0].source.as_ref().unwrap().value, Source::Rca);
    match c
        .request(Command::Volume { speaker: None, change: VolumeChange::Set(31), force: false, clamp: false })
        .unwrap()
    {
        Outcome::Error(e) => assert_eq!(e.code, ReasonCode::Capped),
        other => panic!("{other:?}"),
    }
}

#[test]
fn watch_streams_changes_from_other_clients() {
    let agent = Agent::start(&[]);
    let mut watcher = agent.client();
    wait_held(&mut watcher);
    ok(watcher.request(Command::Watch).unwrap());
    let mut other = agent.client();
    ok(other
        .request(Command::Volume { speaker: None, change: VolumeChange::Set(5), force: false, clamp: false })
        .unwrap());
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < until, "no event for the change");
        if let AgentLine::Event { event: Event::Speaker { speaker } } = watcher.next_line().unwrap()
            && speaker.volume.as_ref().is_some_and(|v| v.value == 5 && !v.pending)
        {
            break;
        }
    }
}

#[test]
fn single_instance() {
    let agent = Agent::start(&[]);
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_detent-agent"))
        .args(["--pipe", &agent.pipe, "--transport", "sim", "--log", "warn"])
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "a second agent exits cleanly");
    let mut c = agent.client();
    ok(c.request(Command::Speakers).unwrap());
}

/// Raw line-level behaviour: version check, unknown commands, malformed lines.
#[test]
fn protocol_errors() {
    let agent = Agent::start(&[]);
    let raw = |lines: &[&str]| -> Vec<String> {
        let file = OpenOptions::new().read(true).write(true).open(&agent.pipe).unwrap();
        let mut w = file.try_clone().unwrap();
        for l in lines {
            w.write_all(format!("{l}\n").as_bytes()).unwrap();
        }
        BufReader::new(file).lines().take(lines.len()).map_while(Result::ok).collect()
    };
    let hello = md_protocol::encode(&ClientLine::Hello { protocol: 1, client: "raw".into() });
    let hello = hello.trim_end();

    let out = raw(&[r#"{"op":"hello","protocol":2,"client":"future"}"#]);
    assert!(out[0].contains(r#""code":"protocol""#) && out[0].contains("unsupported protocol 2"), "{out:?}");

    let out = raw(&[
        hello,
        r#"{"op":"request","id":7,"command":{"type":"teleport"}}"#,
        r#"{"op":"request","id":8,"command":{"type":"speakers"}}"#,
    ]);
    assert!(out[1].contains(r#""id":7"#) && out[1].contains(r#""code":"invalid""#), "{out:?}");
    assert!(out[2].contains(r#""id":8"#) && out[2].contains(r#""ok""#), "connection survives: {out:?}");

    let out = raw(&[hello, "this is not json"]);
    assert!(out[1].contains(r#""op":"error""#) && out[1].contains(r#""code":"protocol""#), "{out:?}");

    let out = raw(&[r#"{"op":"request","id":1,"command":{"type":"speakers"}}"#]);
    assert!(out[0].contains("first line must be hello"), "{out:?}");
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("md-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// ADR 0011 resident policy against a stub GUI: first open starts it with --show, later opens
/// send `show_gui`, a crash restarts it hidden, and the next open shows it again.
#[test]
fn gui_launcher_is_resident_and_restarts_after_a_crash() {
    let dir = temp_dir("gui");
    let out = dir.join("stub.txt");
    let out_s = out.to_str().unwrap();
    let agent = Agent::start_with(&["--gui", env!("CARGO_BIN_EXE_gui-stub")], &[("MD_GUI_STUB_OUT", out_s)]);
    let read = || std::fs::read_to_string(&out).unwrap_or_default();
    let lines = |prefix: &str| read().lines().filter(|l| l.starts_with(prefix)).count();
    let mut c = agent.client();

    ok(c.request(Command::OpenGui { view: md_protocol::GuiView::Panel }).unwrap());
    wait_for("first start with --show", || lines("start") == 1 && lines("show") == 1);
    // The stub must be watching before a show event can reach it.
    wait_for("stub connected", || {
        ok(c.request(Command::OpenGui { view: md_protocol::GuiView::Panel }).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        lines("show") >= 2
    });
    assert_eq!(lines("start"), 1, "resident: no second process");

    let pid: u32 = read().lines().next().unwrap().trim_start_matches("start ").parse().unwrap();
    let killed =
        std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output().unwrap();
    assert!(killed.status.success());
    wait_for("hidden restart", || lines("start") == 2);
    let shows = lines("show");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lines("show"), shows, "restarted hidden, not shown");
    wait_for("show after restart", || {
        ok(c.request(Command::OpenGui { view: md_protocol::GuiView::Panel }).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        lines("show") > shows
    });
    assert_eq!(lines("start"), 2);
    drop(c);
    drop(agent);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_gui_without_a_gui_says_so() {
    // A GUI path that doesn't exist (the real detent-gui.exe may sit next to the agent).
    let agent = Agent::start(&["--gui", r"C:\nonexistent\detent-gui.exe"]);
    match agent.client().request(Command::OpenGui { view: md_protocol::GuiView::Panel }).unwrap() {
        Outcome::Error(e) => {
            assert_eq!(e.code, ReasonCode::Unsupported);
            assert!(e.message.contains("starting the GUI failed"), "{}", e.message);
        }
        other => panic!("{other:?}"),
    }
}

/// ADR 0006/0013: a timed release survives an agent restart via state.toml.
#[test]
fn paused_state_survives_a_restart() {
    let dir = temp_dir("state");
    let cfg = dir.to_str().unwrap();
    {
        let agent = Agent::start(&["--config-dir", cfg]);
        let mut c = agent.client();
        wait_held(&mut c);
        ok(c.request(Command::Release { speaker: None, for_secs: Some(3600) }).unwrap());
        wait_for("state.toml", || {
            std::fs::read_to_string(dir.join("state.toml")).is_ok_and(|t| t.contains("released = true"))
        });
    } // agent killed
    let agent = Agent::start(&["--config-dir", cfg]);
    let mut c = agent.client();
    let s = ok(c.request(Command::Status { speaker: None, refresh: false }).unwrap()).speakers.remove(0);
    assert_eq!(s.link.state, LinkState::Released);
    let left = s.link.resume_in_secs.unwrap();
    assert!((3500..=3600).contains(&left), "timed release continues: {left} s");
    ok(c.request(Command::Resume { speaker: None }).unwrap());
    wait_for("state cleared", || {
        std::fs::read_to_string(dir.join("state.toml")).is_ok_and(|t| !t.contains("released"))
    });
    drop(c);
    drop(agent);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn speakers_are_added_forgotten_and_configured_over_the_pipe() {
    let dir = temp_dir("manage");
    let cfg = dir.to_str().unwrap();
    let agent = Agent::start(&["--config-dir", cfg, "--sim-speakers", "1"]);
    let mut c = agent.client();

    // Three more simulated speakers can be added; none is added twice.
    let paired = ok(c.request(Command::Paired).unwrap()).paired.unwrap();
    assert_eq!(paired.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["desk", "kitchen", "studio"]);
    let desk = paired[0].device.clone();
    let added = ok(c.request(Command::Add { device: desk.clone(), name: Some("Desk".into()) }).unwrap());
    assert_eq!((added.speakers[0].key.as_str(), added.speakers[0].name.as_str()), ("desk", "Desk"));
    assert_eq!(ok(c.request(Command::Paired).unwrap()).paired.unwrap().len(), 2);
    match c.request(Command::Add { device: desk, name: None }).unwrap() {
        Outcome::Error(e) => assert_eq!(e.code, ReasonCode::Invalid),
        other => panic!("{other:?}"),
    }
    assert!(std::fs::read_to_string(dir.join("devices.toml")).unwrap().contains("[speakers.desk]"));
    // The first speaker became the picked one when the second arrived.
    let toml = std::fs::read_to_string(dir.join("preferences.toml")).unwrap();
    assert!(toml.contains("default_speaker = \"living\""), "{toml}");

    // Preferences apply at once, persist, and reach watchers.
    let mut watcher = agent.client();
    ok(watcher.request(Command::Watch).unwrap());
    let mut prefs = ok(c.request(Command::Preferences).unwrap()).preferences.unwrap();
    assert_eq!(prefs.name(&md_protocol::SpeakerKey::new("desk").unwrap()).as_deref(), Some("Desk"));
    let living = md_protocol::SpeakerKey::new("living").unwrap();
    let entry = prefs.speakers.entry(living.clone()).or_default();
    entry.limit = Some(12);
    entry.inputs.insert(Source::Aux, "This PC".into());
    prefs.default_speaker = Some(living.clone());
    let stored = ok(c.request(Command::SetPreferences { preferences: prefs.clone() }).unwrap()).preferences;
    assert_eq!(stored.as_ref(), Some(&prefs));
    let toml = std::fs::read_to_string(dir.join("preferences.toml")).unwrap();
    assert!(toml.contains("limit = 12") && toml.contains("aux = \"This PC\""), "{toml}");
    wait_for("the preferences event", || {
        matches!(watcher.next_line(), Ok(AgentLine::Event { event: Event::Preferences { .. } }))
    });
    wait_held(&mut c);
    let wheel = Command::Volume { speaker: None, change: VolumeChange::By(10), force: false, clamp: true };
    let s = ok(c.request(wheel).unwrap()).speakers.remove(0);
    assert_eq!((s.key.as_str(), s.volume.unwrap().value, s.volume_limit), ("living", 12, Some(12)));

    let mut bad = prefs.clone();
    bad.volume_cap = 0;
    match c.request(Command::SetPreferences { preferences: bad }).unwrap() {
        Outcome::Error(e) => assert_eq!(e.code, ReasonCode::Invalid),
        other => panic!("{other:?}"),
    }

    // Forget: gone from the agent and the files, listed as paired again.
    let left =
        ok(c.request(Command::Forget { speaker: md_protocol::SpeakerKey::new("desk").unwrap() }).unwrap());
    assert_eq!(left.speakers.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), ["living"]);
    assert!(!std::fs::read_to_string(dir.join("devices.toml")).unwrap().contains("desk"));
    assert!(!std::fs::read_to_string(dir.join("preferences.toml")).unwrap().contains("Desk"));
    assert_eq!(ok(c.request(Command::Paired).unwrap()).paired.unwrap().len(), 3);
}

#[test]
fn one_of_several_speakers_is_always_picked() {
    let dir = temp_dir("pick");
    let agent = Agent::start(&["--config-dir", dir.to_str().unwrap(), "--sim-speakers", "3"]);
    let mut c = agent.client();
    wait_held(&mut c);
    let change = |c: &mut Client| {
        let by = Command::Volume { speaker: None, change: VolumeChange::By(-1), force: false, clamp: true };
        ok(c.request(by).unwrap()).speakers.remove(0).key.as_str().to_string()
    };
    let picked = |c: &mut Client| {
        let p = ok(c.request(Command::Preferences).unwrap()).preferences.unwrap();
        p.default_speaker.map(|k| k.as_str().to_string())
    };
    // Nothing stored: the first one, for commands and for the panel alike.
    assert_eq!((picked(&mut c).as_deref(), change(&mut c).as_str()), (Some("desk"), "desk"));
    // Forgetting the picked one picks the next.
    ok(c.request(Command::Forget { speaker: md_protocol::SpeakerKey::new("desk").unwrap() }).unwrap());
    assert_eq!((picked(&mut c).as_deref(), change(&mut c).as_str()), (Some("kitchen"), "kitchen"));
}

#[test]
fn pairing_finds_a_speaker_and_can_be_cancelled() {
    let dir = temp_dir("pair");
    let cfg = dir.to_str().unwrap();
    let agent = Agent::start(&["--config-dir", cfg, "--sim-speakers", "1"]);
    let mut c = agent.client();

    // The simulator "pairs" the first speaker not yet added, ready for `add`.
    let found = ok(c.request(Command::Pair).unwrap()).paired.unwrap().remove(0);
    assert_eq!(found.name, "desk");
    let added = ok(c.request(Command::Add { device: found.device, name: None }).unwrap());
    assert!(added.speakers.iter().any(|s| s.key.as_str() == "desk"));

    // A cancel from another connection stops a pair that is still looking.
    let mut waiting = agent.client();
    let pairing = std::thread::spawn(move || waiting.request(Command::Pair).unwrap());
    std::thread::sleep(std::time::Duration::from_millis(300));
    ok(c.request(Command::PairCancel).unwrap());
    match pairing.join().unwrap() {
        Outcome::Error(e) => assert_eq!(e.code, ReasonCode::Invalid),
        other => panic!("{other:?}"),
    }
}
