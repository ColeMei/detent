//! Windows platform pieces of the agent and its clients.
//!
//! - [`identity`]: the current user's SID and a process's user SID.
//! - `clock` (feature): local times in the Windows time format.
//! - [`pipe`]: the agent's per-user named pipe (ADR 0009): an access-restricted server and a
//!   client that verifies the server runs as the same user.
//! - `ble` (feature): the WinRT Bluetooth LE transport.
//! - `tray` (feature): the notification-area icon (ADR 0011), placeholder visuals.
//! - `autostart` (feature): the opt-in sign-in start entry.
#![allow(unsafe_code)] // Win32 calls; every unsafe block states its invariant.

#[cfg(feature = "autostart")]
pub mod autostart;
#[cfg(feature = "ble")]
pub mod ble;
#[cfg(feature = "clock")]
pub mod clock;
pub mod identity;
pub mod pipe;
#[cfg(feature = "tray")]
pub mod tray;
