//! `detent-gui --start`: what the sign-in entry and the Start menu run. Starts the agent without
//! a console window if it isn't running (the agent is a console program, so Windows would
//! otherwise open a terminal for it), optionally asks it to show the panel, then exits. Never
//! opens a window itself: the agent starts the resident GUI when one is needed.

use md_protocol::{Command, GuiView};
use md_windows::pipe::{Client, ClientError};
use std::time::{Duration, Instant};

const CLIENT: &str = concat!("detent-gui-start/", env!("CARGO_PKG_VERSION"));

/// How long to wait for a just-started agent's pipe before giving up on `show`.
const AGENT_UP: Duration = Duration::from_secs(10);

/// `pipe` is the full pipe name; `pipe_arg` the short one passed on to a new agent.
pub fn start(pipe: &str, pipe_arg: Option<&str>, show: Option<GuiView>) {
    let mut client = match Client::connect(pipe, CLIENT) {
        Ok(c) => Some(c),
        Err(ClientError::NotRunning) => {
            if let Err(e) = spawn_agent(pipe_arg) {
                crate::log(|| format!("start: {e}"));
                return;
            }
            None
        }
        Err(e) => {
            crate::log(|| format!("start: {e}"));
            return;
        }
    };
    let Some(view) = show else { return };
    if client.is_none() {
        let until = Instant::now() + AGENT_UP;
        while client.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
            client = Client::connect(pipe, CLIENT).ok();
        }
    }
    // Started from the Start menu, this process may bring a window to the front; let the
    // panel do so (the resident GUI is another process).
    crate::win::allow_any_foreground();
    if let Some(mut c) = client
        && let Err(e) = c.request(Command::OpenGui { view })
    {
        crate::log(|| format!("start: open_gui: {e}"));
    }
}

fn spawn_agent(pipe_arg: Option<&str>) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("detent-agent.exe")))
        .filter(|p| p.exists())
        .ok_or("detent-agent.exe was not found next to the GUI")?;
    let mut cmd = std::process::Command::new(exe);
    if let Some(p) = pipe_arg {
        cmd.args(["--pipe", p]);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start the agent: {e}"))
}
