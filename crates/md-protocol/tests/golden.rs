//! Contract tests: the exact lines from `docs/protocol.md` parse and re-serialise unchanged.

use md_protocol::*;

fn round_trip_client(line: &str) -> ClientLine {
    let parsed: ClientLine = decode(line).expect(line);
    assert_eq!(encode(&parsed).trim_end(), line, "client line re-serialises unchanged");
    parsed
}

fn round_trip_agent(line: &str) -> AgentLine {
    let parsed: AgentLine = decode(line).expect(line);
    assert_eq!(encode(&parsed).trim_end(), line, "agent line re-serialises unchanged");
    parsed
}

fn key(s: &str) -> SpeakerKey {
    SpeakerKey::new(s).unwrap()
}

#[test]
fn handshake() {
    assert_eq!(
        round_trip_client(r#"{"op":"hello","protocol":1,"client":"detent-cli/0.1.0"}"#),
        ClientLine::Hello { protocol: 1, client: "detent-cli/0.1.0".into() }
    );
    round_trip_agent(r#"{"op":"hello","protocol":1,"agent":"detent-agent/0.1.0"}"#);
    round_trip_agent(
        r#"{"op":"error","error":{"code":"protocol","message":"unsupported protocol 2; this agent speaks 1"}}"#,
    );
}

#[test]
fn commands() {
    let cases = [
        (r#"{"op":"request","id":1,"command":{"type":"speakers"}}"#, Command::Speakers),
        (
            r#"{"op":"request","id":2,"command":{"type":"status","speaker":"living","refresh":true}}"#,
            Command::Status { speaker: Some(key("living")), refresh: true },
        ),
        (
            r#"{"op":"request","id":3,"command":{"type":"volume","change":{"by":2}}}"#,
            Command::Volume { speaker: None, change: VolumeChange::By(2), force: false, clamp: false },
        ),
        (
            r#"{"op":"request","id":4,"command":{"type":"volume","speaker":"living","change":{"set":20},"force":true}}"#,
            Command::Volume {
                speaker: Some(key("living")),
                change: VolumeChange::Set(20),
                force: true,
                clamp: false,
            },
        ),
        (
            r#"{"op":"request","id":5,"command":{"type":"source","source":"aux"}}"#,
            Command::Source { speaker: None, source: Source::Aux },
        ),
        (
            r#"{"op":"request","id":6,"command":{"type":"release","for_secs":1800}}"#,
            Command::Release { speaker: None, for_secs: Some(1800) },
        ),
        (r#"{"op":"request","id":7,"command":{"type":"resume"}}"#, Command::Resume { speaker: None }),
        (r#"{"op":"request","id":8,"command":{"type":"watch"}}"#, Command::Watch),
        (
            r#"{"op":"request","id":9,"command":{"type":"open_gui"}}"#,
            Command::OpenGui { view: GuiView::Panel },
        ),
        (
            r#"{"op":"request","id":10,"command":{"type":"open_gui","view":"settings"}}"#,
            Command::OpenGui { view: GuiView::Settings },
        ),
        (
            r#"{"op":"request","id":11,"command":{"type":"volume","change":{"by":1},"clamp":true}}"#,
            Command::Volume { speaker: None, change: VolumeChange::By(1), force: false, clamp: true },
        ),
        (r#"{"op":"request","id":12,"command":{"type":"paired"}}"#, Command::Paired),
        (
            r#"{"op":"request","id":13,"command":{"type":"add","device":"opaque","name":"Desk"}}"#,
            Command::Add { device: "opaque".into(), name: Some("Desk".into()) },
        ),
        (
            r#"{"op":"request","id":14,"command":{"type":"forget","speaker":"living"}}"#,
            Command::Forget { speaker: key("living") },
        ),
        (r#"{"op":"request","id":15,"command":{"type":"preferences"}}"#, Command::Preferences),
        (r#"{"op":"request","id":16,"command":{"type":"quit"}}"#, Command::Quit),
        (r#"{"op":"request","id":17,"command":{"type":"pair"}}"#, Command::Pair),
        (r#"{"op":"request","id":18,"command":{"type":"pair_cancel"}}"#, Command::PairCancel),
    ];
    for (line, want) in cases {
        match round_trip_client(line) {
            ClientLine::Request { command, .. } => assert_eq!(command, want, "{line}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn reply_and_event() {
    let ok = r#"{"op":"reply","id":3,"ok":{"speakers":[{"key":"living","name":"Living room","model":"Woburn III","firmware":"8.2.4","link":{"state":"held","since_ms":5400},"volume":{"value":11,"origin":"own_write","age_ms":0,"pending":true,"live":true},"volume_max":31,"source":{"value":"aux","origin":"read","age_ms":5300,"live":true},"sources":["bluetooth","aux","rca"]}]}}"#;
    match round_trip_agent(ok) {
        AgentLine::Reply { id: 3, outcome: Outcome::Ok(data) } => {
            let s = &data.speakers[0];
            assert_eq!(s.link.state, LinkState::Held);
            assert_eq!(s.volume.as_ref().unwrap().value, 11);
            assert!(s.volume.as_ref().unwrap().pending);
        }
        other => panic!("{other:?}"),
    }
    let err = r#"{"op":"reply","id":4,"error":{"code":"capped","message":"+9 exceeds the +6 cap; add force to override"}}"#;
    match round_trip_agent(err) {
        AgentLine::Reply { outcome: Outcome::Error(e), .. } => assert_eq!(e.code.exit_code(), 7),
        other => panic!("{other:?}"),
    }
    round_trip_agent(
        r#"{"op":"event","event":{"type":"speaker","speaker":{"key":"desk","name":"desk","link":{"state":"waiting","reason":"in_use","since_ms":12000},"sources":[]}}}"#,
    );
    round_trip_agent(
        r#"{"op":"event","event":{"type":"error","speaker":"living","error":{"code":"unreachable","message":"write failed; volume reverted to 9"}}}"#,
    );
}

#[test]
fn forward_compatible() {
    // Unknown fields and enum values from a newer agent don't break an older client.
    let line = r#"{"op":"event","event":{"type":"speaker","speaker":{"key":"x","name":"x","link":{"state":"sleeping","reason":"new_reason","since_ms":1,"extra":true},"source":{"value":"spdif","origin":"magic","age_ms":1,"live":false},"sources":["aux","spdif"],"eq":[5,5]}}}"#;
    let parsed: AgentLine = decode(line).unwrap();
    let AgentLine::Event { event: Event::Speaker { speaker } } = parsed else { panic!() };
    assert_eq!(speaker.link.state, LinkState::Unknown);
    assert_eq!(speaker.source.unwrap().value, Source::Unknown);
    assert_eq!(speaker.sources, vec![Source::Aux, Source::Unknown]);
    let parsed: AgentLine = decode(r#"{"op":"event","event":{"type":"battery","level":3}}"#).unwrap();
    assert_eq!(parsed, AgentLine::Event { event: Event::Unknown });
}

#[test]
fn rejects_bad_input() {
    assert_eq!(decode::<ClientLine>("not json").unwrap_err().code, ReasonCode::Protocol);
    assert!(
        decode::<ClientLine>(
            r#"{"op":"request","id":1,"command":{"type":"volume","speaker":"Living Room","change":{"by":1}}}"#
        )
        .is_err()
    );
    let long = format!("\"{}\"", "a".repeat(MAX_LINE + 1));
    assert_eq!(decode::<ClientLine>(&long).unwrap_err().code, ReasonCode::Protocol);
}

#[test]
fn keys_and_sources() {
    assert!(SpeakerKey::new("living-room-2").is_ok());
    for bad in ["", "-x", "Living", "a b", &"a".repeat(33)] {
        assert!(SpeakerKey::new(bad).is_err(), "{bad:?}");
    }
    assert_eq!(Source::parse("BT"), Some(Source::Bluetooth));
    assert_eq!(Source::parse("usb-c"), Some(Source::UsbC));
    assert_eq!(Source::parse("spdif"), None);
    // Exit codes are distinct and stable.
    let codes: std::collections::HashSet<i32> = [
        ReasonCode::Released,
        ReasonCode::InUse,
        ReasonCode::Unreachable,
        ReasonCode::Timeout,
        ReasonCode::Capped,
        ReasonCode::Unsupported,
        ReasonCode::Invalid,
        ReasonCode::Protocol,
        ReasonCode::Internal,
    ]
    .iter()
    .map(|c| c.exit_code())
    .collect();
    assert_eq!(codes.len(), 9);
}

#[test]
fn preferences_round_trip() {
    let line = r#"{"op":"request","id":1,"command":{"type":"set_preferences","preferences":{"volume_cap":6,"autostart":false,"wheel":true,"theme":"dark","hotkeys":{"louder":"ctrl+alt+up"},"speakers":{"woburn-iii":{"name":"Living room","limit":24,"inputs":{"bluetooth":"iPad","aux":"This PC"}}}}}}"#;
    let ClientLine::Request { command: Command::SetPreferences { preferences: p }, .. } =
        round_trip_client(line)
    else {
        panic!("not set_preferences")
    };
    let s = &p.speakers[&key("woburn-iii")];
    assert_eq!((s.limit, s.inputs[&Source::Aux].as_str()), (Some(24), "This PC"));
    assert_eq!(p.hotkeys.louder.as_deref(), Some("ctrl+alt+up"));

    round_trip_agent(r#"{"op":"event","event":{"type":"speaker_removed","speaker":"living"}}"#);
    round_trip_agent(r#"{"op":"event","event":{"type":"show_gui","view":"setup"}}"#);
    round_trip_agent(r#"{"op":"event","event":{"type":"show_gui"}}"#);
    round_trip_agent(
        r#"{"op":"event","event":{"type":"wheel","speaker":"living","steps":-1,"anchor":{"left":1800,"top":1040,"right":1824,"bottom":1080}}}"#,
    );
}
