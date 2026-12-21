//! Human output: short readable lines, e.g. `living (Woburn III): vol 9/31, AUX, held`.

use md_protocol::{Event, LinkState, Source, SpeakerSnapshot, Value, WaitReason};

pub fn snapshot(s: &SpeakerSnapshot) -> String {
    let title = match &s.model {
        Some(model) if *model != s.name => format!("{} ({model})", s.name),
        _ => s.name.clone(),
    };
    let label = if s.key.as_str() == s.name { title } else { format!("{title} [{}]", s.key) };
    let mut parts = vec![];
    if let Some(v) = &s.volume {
        let max = s.volume_max.map(|m| format!("/{m}")).unwrap_or_default();
        parts.push(format!("vol {}{max}{}", v.value, marks(v)));
    }
    if let Some(v) = &s.source {
        parts.push(format!("{}{}", source_label(v.value), marks(v)));
    }
    parts.push(link(s));
    format!("{label}: {}", parts.join(", "))
}

pub fn event(e: &Event) -> Option<String> {
    match e {
        Event::Speaker { speaker } => Some(snapshot(speaker)),
        Event::Error { speaker, error } => Some(format!("{speaker}: error: {}", error.message)),
        Event::SpeakerRemoved { speaker } => Some(format!("{speaker}: forgotten")),
        Event::ShowGui { .. } | Event::Wheel { .. } | Event::Preferences { .. } | Event::Unknown => None,
    }
}

fn marks<T>(v: &Value<T>) -> String {
    if v.pending {
        " (pending)".into()
    } else if !v.live {
        format!(" · {}", age(v.age_ms))
    } else {
        String::new()
    }
}

fn link(s: &SpeakerSnapshot) -> String {
    match (s.link.state, s.link.reason) {
        (LinkState::Held, _) => "held".into(),
        (LinkState::Connecting, _) => "connecting".into(),
        (LinkState::Waiting, Some(WaitReason::InUse)) => "waiting (in use by another device)".into(),
        (LinkState::Waiting, Some(WaitReason::NotSeen)) => {
            "waiting (not seen: off, out of range, or in use by another device)".into()
        }
        (LinkState::Waiting, Some(WaitReason::Retrying)) => {
            "waiting (found, connection failing; retrying)".into()
        }
        (LinkState::Waiting, _) => "waiting".into(),
        (LinkState::Released, _) => match s.link.resume_in_secs {
            Some(secs) => format!("released (resumes in {})", span(secs)),
            None => "released".into(),
        },
        (LinkState::Unknown, _) => "unknown".into(),
    }
}

fn source_label(s: Source) -> String {
    match s {
        Source::Bluetooth => "Bluetooth".into(),
        Source::Aux | Source::Rca | Source::Hdmi => s.name().to_uppercase(),
        other => other.name().replace('_', " "),
    }
}

fn age(ms: u64) -> String {
    format!("{} ago", span(ms / 1000))
}

fn span(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs.div_ceil(60)),
        _ => format!("{} h {} min", secs / 3600, (secs % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use md_protocol::*;

    fn snap(state: LinkState, live: bool) -> SpeakerSnapshot {
        SpeakerSnapshot {
            key: SpeakerKey::new("living").unwrap(),
            name: "Woburn III".into(),
            model: Some("Woburn III".into()),
            firmware: Some("8.2.4".into()),
            link: Link { state, reason: None, since_ms: 0, resume_in_secs: None },
            volume: Some(Value { value: 9, origin: Origin::Read, age_ms: 600_000, pending: false, live }),
            volume_max: Some(31),
            volume_limit: None,
            source: Some(Value {
                value: Source::Aux,
                origin: Origin::Read,
                age_ms: 600_000,
                pending: false,
                live,
            }),
            sources: vec![Source::Bluetooth, Source::Aux, Source::Rca],
        }
    }

    #[test]
    fn lines() {
        assert_eq!(snapshot(&snap(LinkState::Held, true)), "Woburn III [living]: vol 9/31, AUX, held");
        assert_eq!(
            snapshot(&snap(LinkState::Released, false)),
            "Woburn III [living]: vol 9/31 · 10 min ago, AUX · 10 min ago, released"
        );
        let mut s = snap(LinkState::Waiting, false);
        s.link.reason = Some(WaitReason::InUse);
        s.volume = None;
        s.source = None;
        assert_eq!(snapshot(&s), "Woburn III [living]: waiting (in use by another device)");
        let mut s = snap(LinkState::Released, false);
        s.link.resume_in_secs = Some(1_790);
        assert!(snapshot(&s).ends_with("released (resumes in 30 min)"));
    }
}
