//! The agent's named pipe (ADR 0009, `docs/protocol.md` § Transport).
//!
//! - Server: a DACL granting access to the current user only, remote clients rejected, and the
//!   first instance created exclusively (single-instance detection).
//! - Client: synchronous (the CLI stays free of an async runtime), and it refuses to talk to a
//!   server process running as another user (protects against pipe squatting).

use crate::identity;
use md_protocol::{AgentLine, ClientLine, Command, MAX_LINE, Outcome, PROTOCOL_VERSION};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::core::HSTRING;

/// Provisional base name (the product is named in Phase 3).
const BASE: &str = "detent-agent";
const PREFIX: &str = r"\\.\pipe\";

/// The agent pipe for the current user: `\\.\pipe\detent-agent-<SID>`.
pub fn default_name() -> io::Result<String> {
    Ok(format!("{PREFIX}{BASE}-{}", identity::current_user_sid()?))
}

/// Accepts a bare name (`test-1`) or a full path (`\\.\pipe\test-1`).
pub fn full_name(name: &str) -> String {
    if name.starts_with(PREFIX) { name.to_string() } else { format!("{PREFIX}{name}") }
}

// ---------------------------------------------------------------------------------------------
// Server

/// Security attributes admitting only the current user. Keep it alive while creating instances.
#[derive(Debug)]
pub struct PipeSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

// SAFETY: the descriptor is an immutable LocalAlloc'd block owned by this value; the raw pointers
// are only read by CreateNamedPipe while `&mut self` is held.
unsafe impl Send for PipeSecurity {}

impl PipeSecurity {
    pub fn current_user() -> io::Result<Self> {
        let sid = identity::current_user_sid()?;
        // Protected DACL, one ACE: generic all for this user. No inheritance, no other principals.
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid SDDL string; the descriptor is LocalAlloc'd and freed in Drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xffff))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        Ok(Self { descriptor, attributes })
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        // SAFETY: frees the descriptor allocated in `current_user` exactly once.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.descriptor.0)));
        }
    }
}

/// Creates one server instance. `first` makes creation fail with `AlreadyRunning` if any
/// instance of this name exists (another agent owns it).
pub fn create_server(
    name: &str,
    first: bool,
    security: &mut PipeSecurity,
) -> Result<NamedPipeServer, ServerError> {
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first).reject_remote_clients(true).pipe_mode(PipeMode::Byte);
    // SAFETY: the attributes point at a valid descriptor owned by `security`, alive for the call.
    let result = unsafe {
        opts.create_with_security_attributes_raw(
            name,
            &mut security.attributes as *mut SECURITY_ATTRIBUTES as *mut c_void,
        )
    };
    match result {
        Ok(server) => Ok(server),
        // ERROR_ACCESS_DENIED: an instance already exists (first-instance flag) or belongs to
        // another user. Either way this process must not serve.
        Err(e) if first && e.raw_os_error() == Some(5) => Err(ServerError::AlreadyRunning),
        Err(e) => Err(ServerError::Io(e)),
    }
}

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("another agent is already running for this user")]
    AlreadyRunning,
    #[error(transparent)]
    Io(#[from] io::Error),
}

// ---------------------------------------------------------------------------------------------
// Client

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("the agent is not running")]
    NotRunning,
    #[error("the pipe is served by a process of another user; refusing to connect")]
    WrongOwner,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A synchronous protocol client.
#[derive(Debug)]
pub struct Client {
    reader: BufReader<File>,
    writer: File,
    next_id: u64,
    /// The agent's self-description from the handshake.
    pub agent: String,
}

impl Client {
    /// Opens the pipe (waiting up to 2 s while all instances are busy), checks the server's
    /// user, and performs the handshake.
    pub fn connect(name: &str, client: &str) -> Result<Client, ClientError> {
        let busy_until = Instant::now() + Duration::from_secs(2);
        let file = loop {
            match OpenOptions::new().read(true).write(true).open(name) {
                Ok(f) => break f,
                Err(e) if e.raw_os_error() == Some(2) => return Err(ClientError::NotRunning), // FILE_NOT_FOUND
                Err(e) if e.raw_os_error() == Some(231) && Instant::now() < busy_until => {
                    std::thread::sleep(Duration::from_millis(20)); // PIPE_BUSY
                }
                Err(e) => return Err(e.into()),
            }
        };
        verify_owner(&file)?;
        let writer = file.try_clone()?;
        let mut c = Client { reader: BufReader::new(file), writer, next_id: 1, agent: String::new() };
        c.send(&ClientLine::Hello { protocol: PROTOCOL_VERSION, client: client.to_string() })?;
        match c.next_line()? {
            AgentLine::Hello { protocol, agent } if protocol == PROTOCOL_VERSION => c.agent = agent,
            AgentLine::Error { error } => return Err(ClientError::Protocol(error.message)),
            other => return Err(ClientError::Protocol(format!("unexpected handshake reply: {other:?}"))),
        }
        Ok(c)
    }

    pub fn send(&mut self, line: &ClientLine) -> Result<(), ClientError> {
        self.writer.write_all(md_protocol::encode(line).as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    /// Sends a command and waits for its reply, skipping any events in between.
    pub fn request(&mut self, command: Command) -> Result<Outcome, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&ClientLine::Request { id, command })?;
        loop {
            match self.next_line()? {
                AgentLine::Reply { id: got, outcome } if got == id => return Ok(outcome),
                AgentLine::Event { .. } => continue,
                AgentLine::Error { error } => return Err(ClientError::Protocol(error.message)),
                other => return Err(ClientError::Protocol(format!("unexpected line: {other:?}"))),
            }
        }
    }

    /// Reads the next line (events after `watch`).
    pub fn next_line(&mut self) -> Result<AgentLine, ClientError> {
        let text = self.next_raw()?;
        md_protocol::decode(&text).map_err(|e| ClientError::Protocol(e.message))
    }

    /// Reads the next raw line (for `--json` pass-through).
    pub fn next_raw(&mut self) -> Result<String, ClientError> {
        let mut buf = Vec::new();
        let n = (&mut self.reader).take(MAX_LINE as u64 + 2).read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Err(ClientError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the agent closed the connection",
            )));
        }
        if !buf.ends_with(b"\n") {
            return Err(ClientError::Protocol("line too long".into()));
        }
        String::from_utf8(buf).map_err(|_| ClientError::Protocol("line is not UTF-8".into()))
    }
}

fn verify_owner(file: &File) -> Result<(), ClientError> {
    let mut pid = 0u32;
    // SAFETY: the handle is a connected pipe client handle owned by `file`.
    unsafe { GetNamedPipeServerProcessId(HANDLE(file.as_raw_handle()), &mut pid) }
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xffff))?;
    if identity::process_user_sid(pid)? == identity::current_user_sid()? {
        Ok(())
    } else {
        Err(ClientError::WrongOwner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(full_name("t1"), r"\\.\pipe\t1");
        assert_eq!(full_name(r"\\.\pipe\t1"), r"\\.\pipe\t1");
        let n = default_name().unwrap();
        assert!(n.starts_with(r"\\.\pipe\detent-agent-S-1-"));
    }
}
