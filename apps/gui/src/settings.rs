//! What the Settings window shows and how its edits change the preferences (spec §11). Pure:
//! no Slint, no agent, so it is tested here.

use crate::view::input_label;
use md_protocol::{MAX_NAME, Preferences, Source, SpeakerKey, SpeakerSnapshot};

/// Inputs in the order the panel shows them.
const INPUT_ORDER: [Source; 3] = [Source::Aux, Source::Rca, Source::Bluetooth];

/// One input-name field ("AUX": what the user calls what's plugged in there).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputField {
    pub source: Source,
    pub label: String,
    pub text: String,
}

/// The field texts, set when the window opens (not while someone types).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fields {
    pub key: Option<SpeakerKey>,
    pub name: String,
    pub limit: String,
    pub max: u8,
    pub inputs: Vec<InputField>,
}

pub fn fields(s: Option<&SpeakerSnapshot>, prefs: &Preferences) -> Fields {
    let Some(s) = s else { return Fields { max: 31, ..Fields::default() } };
    let p = prefs.speaker(&s.key);
    let max = s.volume_max.unwrap_or(31);
    let mut order: Vec<Source> = INPUT_ORDER.iter().copied().filter(|x| s.sources.contains(x)).collect();
    order.extend(s.sources.iter().copied().filter(|x| !INPUT_ORDER.contains(x)));
    Fields {
        key: Some(s.key.clone()),
        name: p.and_then(|p| p.name.clone()).unwrap_or_else(|| default_name(s)),
        limit: p.and_then(|p| p.limit).unwrap_or(max).to_string(),
        max,
        inputs: order
            .into_iter()
            .map(|src| InputField {
                source: src,
                label: input_label(src).to_string(),
                text: p.and_then(|p| p.inputs.get(&src).cloned()).unwrap_or_default(),
            })
            .collect(),
    }
}

/// Which physical speaker this is: "WOBURN III · firmware 8.2.4" (parts left out when unknown).
pub fn about(s: &SpeakerSnapshot) -> String {
    let model = s.model.clone().unwrap_or_else(|| s.name.clone());
    match &s.firmware {
        Some(f) => format!("{model} · firmware {f}"),
        None => model,
    }
}

/// The name a speaker has without one set: its model's.
pub fn default_name(s: &SpeakerSnapshot) -> String {
    s.model.clone().unwrap_or_else(|| s.name.clone())
}

/// The name as typed. Empty, or the model's own name, means "use the model name".
pub fn with_name(prefs: &Preferences, s: &SpeakerSnapshot, text: &str) -> Option<Preferences> {
    let t = clip(text);
    let name = (!t.is_empty() && Some(t.as_str()) != s.model.as_deref()).then_some(t);
    let mut p = prefs.clone();
    let entry = p.speakers.entry(s.key.clone()).or_default();
    if entry.name == name {
        return None;
    }
    entry.name = name;
    Some(p)
}

/// "Never go louder than". `None` while the text isn't a usable number (keep typing). The
/// largest step means no limit.
pub fn with_limit(prefs: &Preferences, s: &SpeakerSnapshot, text: &str) -> Option<Preferences> {
    let max = s.volume_max.unwrap_or(31);
    let n: u8 = text.trim().parse().ok()?;
    if !(1..=max).contains(&n) {
        return None;
    }
    let limit = (n < max).then_some(n);
    let mut p = prefs.clone();
    let entry = p.speakers.entry(s.key.clone()).or_default();
    if entry.limit == limit {
        return None;
    }
    entry.limit = limit;
    Some(p)
}

/// "What's on AUX" and so on. Empty removes the name.
pub fn with_input(prefs: &Preferences, key: &SpeakerKey, source: Source, text: &str) -> Option<Preferences> {
    let t = clip(text);
    let mut p = prefs.clone();
    let inputs = &mut p.speakers.entry(key.clone()).or_default().inputs;
    let before = inputs.get(&source).cloned();
    if t.is_empty() {
        inputs.remove(&source);
    } else {
        inputs.insert(source, t.clone());
    }
    (before != inputs.get(&source).cloned()).then_some(p)
}

fn clip(text: &str) -> String {
    text.trim().chars().take(MAX_NAME).collect()
}

// ---------------------------------------------------------------------------------------------
// Shortcuts

/// What a key press does while a shortcut button records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    /// Keep recording; show this hint (empty: the usual one).
    Wait(&'static str),
    Cancel,
    Clear,
    /// The combination, as `md_windows::tray::Hotkey::parse` reads it (`ctrl+alt+up`).
    Set(String),
}

pub const RECORD_HINT: &str = "Press the keys. Esc cancels, Backspace removes it.";
const NEEDS_MODIFIER: &str = "Add Ctrl, Alt, Shift or Win to the key.";
const UNSUPPORTED: &str = "Use a letter, a number, an arrow, F1 to F12 or Page Up and Down.";

/// Turns one Slint key event into a shortcut. Slint sends special keys as private-use
/// characters (`Key.UpArrow` is U+F700 and so on).
pub fn record(text: &str, ctrl: bool, alt: bool, shift: bool, win: bool) -> Recorded {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return Recorded::Wait("") };
    let key = match c {
        '\u{1b}' if !(ctrl || alt || shift || win) => return Recorded::Cancel,
        '\u{8}' if !(ctrl || alt || shift || win) => return Recorded::Clear,
        // Shift, Control, Alt, Meta (left and right): wait for the real key.
        '\u{10}' | '\u{11}' | '\u{12}' | '\u{13}' | '\u{14}' | '\u{15}' | '\u{16}' | '\u{17}' | '\u{18}' => {
            return Recorded::Wait("");
        }
        '\u{F700}' => "up".to_string(),
        '\u{F701}' => "down".into(),
        '\u{F702}' => "left".into(),
        '\u{F703}' => "right".into(),
        '\u{F704}'..='\u{F71B}' => format!("f{}", c as u32 - 0xF704 + 1),
        '\u{F727}' => "insert".into(),
        '\u{F729}' => "home".into(),
        '\u{F72B}' => "end".into(),
        '\u{F72C}' => "pageup".into(),
        '\u{F72D}' => "pagedown".into(),
        '\u{7f}' => "delete".into(),
        ' ' => "space".into(),
        '+' | '=' => "plus".into(),
        '-' | '_' => "minus".into(),
        c if c.is_ascii_alphanumeric() => c.to_ascii_lowercase().to_string(),
        // Ctrl+letter can arrive as a control character.
        c @ '\u{1}'..='\u{1a}' if ctrl => ((b'a' + c as u8 - 1) as char).to_string(),
        _ => return Recorded::Wait(UNSUPPORTED),
    };
    if !(ctrl || alt || shift || win) {
        return Recorded::Wait(NEEDS_MODIFIER);
    }
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [(ctrl, "ctrl"), (alt, "alt"), (shift, "shift"), (win, "win")] {
        if on {
            parts.push(name);
        }
    }
    parts.push(&key);
    Recorded::Set(parts.join("+"))
}

/// `ctrl+alt+up` → `Ctrl+Alt+Up`, for the button.
pub fn shortcut_label(text: &str) -> String {
    text.split('+')
        .map(|p| match p {
            "ctrl" | "control" => "Ctrl".to_string(),
            "alt" => "Alt".into(),
            "shift" => "Shift".into(),
            "win" | "windows" => "Win".into(),
            "pageup" => "Page Up".into(),
            "pagedown" => "Page Down".into(),
            "plus" => "+".into(),
            "minus" => "-".into(),
            p if p.len() > 1 && p.starts_with('f') && p[1..].chars().all(|c| c.is_ascii_digit()) => {
                p.to_uppercase()
            }
            p => {
                let mut c = p.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::sample;
    use md_protocol::LinkState;

    fn speaker() -> SpeakerSnapshot {
        let mut s = sample(LinkState::Held, None, 14);
        s.model = Some("Woburn III".into());
        s.name = "Woburn III".into();
        s
    }

    #[test]
    fn fields_show_defaults_then_preferences() {
        let s = speaker();
        let f = fields(Some(&s), &Preferences::default());
        assert_eq!((f.name.as_str(), f.limit.as_str(), f.max), ("Woburn III", "31", 31));
        let labels: Vec<_> = f.inputs.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["AUX", "RCA", "Bluetooth"]);

        let p = with_limit(&Preferences::default(), &s, "24").unwrap();
        let p = with_input(&p, &s.key, Source::Aux, " This PC ").unwrap();
        let f = fields(Some(&s), &p);
        assert_eq!(f.limit, "24");
        assert_eq!(f.inputs[0].text, "This PC");
        assert_eq!(fields(None, &p), Fields { max: 31, ..Fields::default() });
    }

    #[test]
    fn name_empty_or_model_means_default() {
        let s = speaker();
        let p = with_name(&Preferences::default(), &s, "Living room").unwrap();
        assert_eq!(p.name(&s.key).as_deref(), Some("Living room"));
        assert_eq!(with_name(&p, &s, " Living room "), None, "unchanged");
        assert_eq!(with_name(&p, &s, "").unwrap().name(&s.key), None);
        assert_eq!(with_name(&p, &s, "Woburn III").unwrap().name(&s.key), None);
        let long = "x".repeat(60);
        assert_eq!(with_name(&p, &s, &long).unwrap().name(&s.key).unwrap().len(), MAX_NAME);
    }

    #[test]
    fn limit_takes_only_usable_numbers() {
        let s = speaker();
        let d = Preferences::default();
        for bad in ["", "0", "32", "abc", "-1"] {
            assert_eq!(with_limit(&d, &s, bad), None, "{bad}");
        }
        assert_eq!(with_limit(&d, &s, "31"), None, "the maximum is no limit, already the case");
        let p = with_limit(&d, &s, "12").unwrap();
        assert_eq!(p.speaker(&s.key).unwrap().limit, Some(12));
        assert_eq!(with_limit(&p, &s, "31").unwrap().speaker(&s.key).unwrap().limit, None);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn input_names_set_and_remove() {
        let s = speaker();
        let p = with_input(&Preferences::default(), &s.key, Source::Rca, "iPad, wired").unwrap();
        assert_eq!(p.speaker(&s.key).unwrap().inputs.get(&Source::Rca).unwrap(), "iPad, wired");
        assert_eq!(with_input(&p, &s.key, Source::Rca, "iPad, wired"), None);
        let p = with_input(&p, &s.key, Source::Rca, "  ").unwrap();
        assert!(p.speaker(&s.key).unwrap().inputs.is_empty());
        assert!(p.validate().is_ok());
    }

    #[test]
    fn recording_shortcuts() {
        assert_eq!(record("\u{F700}", true, true, false, false), Recorded::Set("ctrl+alt+up".into()));
        assert_eq!(record("\u{F701}", true, true, false, false), Recorded::Set("ctrl+alt+down".into()));
        assert_eq!(record("K", true, false, true, false), Recorded::Set("ctrl+shift+k".into()));
        assert_eq!(record("\u{b}", true, false, false, false), Recorded::Set("ctrl+k".into()));
        assert_eq!(record("\u{F70F}", false, false, false, true), Recorded::Set("win+f12".into()));
        assert_eq!(record("\u{F72C}", false, true, false, false), Recorded::Set("alt+pageup".into()));
        assert_eq!(record("=", true, false, false, false), Recorded::Set("ctrl+plus".into()));
        assert_eq!(record("\u{1b}", false, false, false, false), Recorded::Cancel);
        assert_eq!(record("\u{8}", false, false, false, false), Recorded::Clear);
        assert_eq!(record("\u{11}", true, false, false, false), Recorded::Wait(""));
        assert_eq!(record("\u{12}", true, true, false, false), Recorded::Wait(""));
        assert_eq!(record("a", false, false, false, false), Recorded::Wait(NEEDS_MODIFIER));
        assert_eq!(record("é", true, false, false, false), Recorded::Wait(UNSUPPORTED));
        // Every combination it records is one the agent can register.
        for (t, c, a, s, w) in [("\u{F700}", true, true, false, false), ("q", false, true, true, false)] {
            let Recorded::Set(k) = record(t, c, a, s, w) else { panic!() };
            assert!(md_windows::tray::Hotkey::parse(&k).is_ok(), "{k}");
        }
    }

    #[test]
    fn shortcut_labels() {
        assert_eq!(shortcut_label("ctrl+alt+up"), "Ctrl+Alt+Up");
        assert_eq!(shortcut_label("shift+win+pagedown"), "Shift+Win+Page Down");
        assert_eq!(shortcut_label("ctrl+f12"), "Ctrl+F12");
        assert_eq!(shortcut_label("alt+plus"), "Alt++");
    }

    #[test]
    fn about_names_the_physical_speaker() {
        let mut s = speaker();
        s.model = Some("WOBURN III".into());
        s.firmware = Some("8.2.4".into());
        assert_eq!(about(&s), "WOBURN III · firmware 8.2.4");
        s.firmware = None;
        assert_eq!(about(&s), "WOBURN III");
    }
}
