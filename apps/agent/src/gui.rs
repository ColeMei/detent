//! GUI launcher (ADR 0011, resident policy). The GUI is a separate client process. The agent
//! starts it on the first `open_gui` (tray click or command) with `--show`; later opens send it
//! a `show_gui` event instead, because it stays running with its window hidden. If it crashes
//! (non-zero exit) the agent restarts it hidden so the next open stays fast, at most
//! [`MAX_RESTARTS`] times per [`RESTART_WINDOW`]. A clean exit is respected until the next open.

use md_protocol::{Event, GuiView};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tracing::{info, warn};

const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(600);

#[derive(Debug)]
pub struct Gui {
    /// The GUI executable (`detent-gui.exe` next to the agent); `None` when it isn't there.
    exe: Option<PathBuf>,
    /// The agent's pipe name, passed on when it isn't the default.
    pipe: Option<String>,
    /// Events for GUI clients (`show_gui`); IPC forwards them to watchers.
    ui: broadcast::Sender<Event>,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// Process id of the running GUI.
    running: Option<u32>,
    crashes: VecDeque<Instant>,
}

impl Gui {
    pub fn new(exe: Option<PathBuf>, pipe: Option<String>) -> Arc<Gui> {
        Arc::new(Gui { exe, pipe, ui: broadcast::channel(16).0, state: Mutex::default() })
    }

    /// Events addressed to the GUI, for IPC watchers.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.ui.subscribe()
    }

    pub fn is_running(&self) -> bool {
        self.state.lock().expect("gui state").running.is_some()
    }

    /// An event for the GUI only (e.g. `wheel`, for the readout).
    pub fn notify(&self, event: Event) {
        let _ = self.ui.send(event);
    }

    /// Shows a GUI window, starting the GUI if needed.
    pub fn open(self: &Arc<Self>, view: GuiView) -> Result<(), String> {
        let running = self.state.lock().expect("gui state").running;
        if let Some(pid) = running {
            md_windows::tray::allow_foreground(pid);
            let _ = self.ui.send(Event::ShowGui { view });
            Ok(())
        } else {
            self.spawn(Some(view))
        }
    }

    /// `show`: the window to show at start (`--show [settings|setup]`); `None` starts hidden.
    fn spawn(self: &Arc<Self>, show: Option<GuiView>) -> Result<(), String> {
        let exe = self.exe.as_ref().ok_or("detent-gui.exe was not found next to the agent")?;
        let mut cmd = std::process::Command::new(exe);
        if let Some(p) = &self.pipe {
            cmd.args(["--pipe", p]);
        }
        match show {
            Some(GuiView::Settings) => cmd.args(["--show", "settings"]),
            Some(GuiView::Setup) => cmd.args(["--show", "setup"]),
            Some(_) => cmd.arg("--show"),
            None => &mut cmd,
        };
        let mut child = cmd.spawn().map_err(|e| format!("starting the GUI failed: {e}"))?;
        let pid = child.id();
        if show.is_some() {
            md_windows::tray::allow_foreground(pid);
        }
        self.state.lock().expect("gui state").running = Some(pid);
        info!(pid, shown = show.is_some(), "GUI started");
        let me = self.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            me.exited(pid, status.map(|s| s.success()).unwrap_or(false));
        });
        Ok(())
    }

    fn exited(self: &Arc<Self>, pid: u32, clean: bool) {
        let restart = {
            let mut st = self.state.lock().expect("gui state");
            if st.running == Some(pid) {
                st.running = None;
            }
            if clean {
                false
            } else {
                let now = Instant::now();
                st.crashes.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
                st.crashes.push_back(now);
                st.crashes.len() <= MAX_RESTARTS
            }
        };
        if clean {
            info!(pid, "GUI exited");
        } else if restart {
            warn!(pid, "GUI exited unexpectedly; restarting it hidden");
            std::thread::sleep(Duration::from_millis(500));
            if let Err(e) = self.spawn(None) {
                warn!("{e}");
            }
        } else {
            warn!(pid, "GUI keeps exiting; not restarting until the next open");
        }
    }
}
