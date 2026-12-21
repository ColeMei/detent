//! Test stub for the GUI launcher (no window). Stands in for the Phase 3 GUI: connects to the
//! agent, watches, and appends what it is asked to do to `--out`. Exits when the agent goes.

use md_protocol::{AgentLine, Command, Event};
use md_windows::pipe::{self, Client};
use std::io::Write;

fn main() {
    let mut pipe_name = None;
    let mut out = None;
    let mut show = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--pipe" => pipe_name = args.next(),
            "--out" => out = args.next(),
            "--show" => show = true,
            _ => {}
        }
    }
    // The agent passes only --pipe/--show; the output file comes from the environment in tests.
    let out = out.or_else(|| std::env::var("MD_GUI_STUB_OUT").ok()).expect("--out or MD_GUI_STUB_OUT");
    let log = |line: &str| {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&out).expect("stub output");
        let _ = writeln!(f, "{line}");
    };
    log(&format!("start {}", std::process::id()));
    if show {
        log("show");
    }
    let name = match pipe_name {
        Some(p) => pipe::full_name(&p),
        None => pipe::default_name().expect("pipe name"),
    };
    let Ok(mut client) = Client::connect(&name, "gui-stub") else { return };
    if client.request(Command::Watch).is_err() {
        return;
    }
    while let Ok(line) = client.next_line() {
        if let AgentLine::Event { event: Event::ShowGui { .. } } = line {
            log("show");
        }
    }
}
