//! Platform-independent core of the agent (ADR 0005).
//!
//! - [`driver`]: pure per-generation translation between logical operations and GATT bytes.
//! - [`transport`]: the one seam to the platform (real Windows BLE, or the simulator).
//! - [`rules`]: pure decision rules (freshness, cap, merging) from ADRs 0006 and 0008.
//! - [`speaker`]: one task per speaker: connection state machine plus its command queue.
//! - [`service`]: the command service clients and hotkeys talk to.
//! - [`state`]: the state store, single source of truth for snapshots and events.
//!
//! Nothing here touches Windows. Device ids are [`DeviceRef`]s and are never printed.

pub mod driver;
pub mod rules;
pub mod service;
pub mod speaker;
pub mod state;
pub mod transport;

mod ids;
pub use ids::{Characteristic, DeviceRef, Uuid};
pub use md_protocol as protocol;
