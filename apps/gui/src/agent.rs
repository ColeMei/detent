//! The GUI's connections to the agent (ADR 0011: the GUI is a client like the CLI).
//!
//! - One watch connection for events. When it closes, the agent has quit, and so does the GUI.
//! - One ordered lane for absolute volume changes from the level control: a drag sends many,
//!   and only the latest one still waiting is sent (they must not overtake each other).
//! - Everything else gets its own short connection on its own thread. The agent answers one
//!   request at a time per connection, and a change while connecting can take 8 seconds, so
//!   nothing here waits behind it.
//!
//! Callbacks run on these threads; callers hop to the UI thread themselves.

use md_protocol::{AgentLine, Command, Event, Outcome, SpeakerSnapshot};
use md_windows::pipe::{Client, ClientError};
use std::sync::{Arc, Condvar, Mutex};

const CLIENT: &str = concat!("detent-gui/", env!("CARGO_PKG_VERSION"));

pub type Done = Box<dyn FnOnce(Result<Outcome, String>) + Send>;

#[derive(Debug)]
pub enum FromAgent {
    /// The reply to `watch`: every speaker.
    Speakers(Vec<SpeakerSnapshot>),
    Event(Box<Event>),
    /// The connection closed (the agent quit) or never opened.
    Closed,
}

fn describe(e: ClientError) -> String {
    match e {
        ClientError::NotRunning => "the agent isn't running".into(),
        other => other.to_string(),
    }
}

/// Watches events on a thread of its own.
pub fn watch(pipe: String, on: impl Fn(FromAgent) + Send + 'static) {
    std::thread::spawn(move || {
        let mut c = match Client::connect(&pipe, CLIENT) {
            Ok(c) => c,
            Err(_) => return on(FromAgent::Closed),
        };
        match c.request(Command::Watch) {
            Ok(Outcome::Ok(d)) => on(FromAgent::Speakers(d.speakers)),
            Ok(Outcome::Error(_)) => return on(FromAgent::Closed),
            Err(_) => return on(FromAgent::Closed),
        }
        loop {
            match c.next_line() {
                Ok(AgentLine::Event { event }) => on(FromAgent::Event(Box::new(event))),
                Ok(_) => {}
                Err(_) => return on(FromAgent::Closed),
            }
        }
    });
}

/// Sends one command on a connection of its own.
pub fn request(pipe: &str, command: Command, done: Done) {
    let pipe = pipe.to_string();
    std::thread::spawn(move || done(once(&pipe, command)));
}

fn once(pipe: &str, command: Command) -> Result<Outcome, String> {
    let mut c = Client::connect(pipe, CLIENT).map_err(describe)?;
    c.request(command).map_err(describe)
}

/// The one job waiting in a [`Lane`], with its wake-up.
type Slot = (Mutex<Option<(Command, Done)>>, Condvar);

/// Latest-wins ordered sender (see the module docs).
#[derive(Clone)]
pub struct Lane {
    slot: Arc<Slot>,
}

impl std::fmt::Debug for Lane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lane")
    }
}

impl Lane {
    pub fn start(pipe: String) -> Lane {
        let lane = Lane { slot: Arc::new((Mutex::new(None), Condvar::new())) };
        let slot = lane.slot.clone();
        std::thread::spawn(move || {
            let mut client: Option<Client> = None;
            loop {
                let (command, done) = {
                    let (lock, cv) = &*slot;
                    let mut g = lock.lock().expect("lane");
                    loop {
                        if let Some(job) = g.take() {
                            break job;
                        }
                        g = cv.wait(g).expect("lane");
                    }
                };
                // One reconnect: the connection may have been idle while the agent restarted.
                let mut result = Err(String::new());
                for _ in 0..2 {
                    if client.is_none() {
                        match Client::connect(&pipe, CLIENT) {
                            Ok(c) => client = Some(c),
                            Err(e) => {
                                result = Err(describe(e));
                                break;
                            }
                        }
                    }
                    match client.as_mut().map(|c| c.request(command.clone())) {
                        Some(Ok(o)) => {
                            result = Ok(o);
                            break;
                        }
                        Some(Err(e)) => {
                            client = None;
                            result = Err(describe(e));
                        }
                        None => {}
                    }
                }
                done(result);
            }
        });
        lane
    }

    /// Replaces whatever is still waiting; that one is answered with `Err("replaced")`.
    pub fn send(&self, command: Command, done: Done) {
        let (lock, cv) = &*self.slot;
        let old = lock.lock().expect("lane").replace((command, done));
        cv.notify_one();
        if let Some((_, old_done)) = old {
            old_done(Err("replaced".into()));
        }
    }
}
