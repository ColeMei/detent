//! The platform seam (ADR 0005): plain GATT, nothing about Marshall. Implemented by the
//! Windows WinRT transport (M4) and the behavioural simulator (`md-sim`).

use crate::{Characteristic, DeviceRef, Uuid};
use std::future::Future;
use thiserror::Error;
use tokio::sync::mpsc::UnboundedReceiver;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    /// The link is down or the device can't be reached right now.
    #[error("device unreachable")]
    Unreachable,
    /// The device rejected or failed the operation (ATT error, protocol error).
    #[error("operation failed: {0}")]
    Failed(String),
}

/// Raw evidence from one short advert scan for a speaker (explains Waiting, ADR 0006). The
/// transport only reports what it saw; [`crate::rules::diagnose`] decides what it means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sighting {
    /// Control-identity packets heard (any: its single control slot is free).
    pub control: u32,
    /// Companion packets heard (Gen III: Google Fast Pair, which advertises even while the
    /// control slot is held): the speaker is on and in range, and we can hear it.
    pub companion: u32,
    /// How long the scan listened (it may stop early once a control packet arrives).
    pub listened: std::time::Duration,
    /// The companion advert can't be attributed to this speaker alone (several speakers with
    /// the same name bound, or several such adverts seen).
    pub ambiguous: bool,
}

/// Pushed by a live link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    Notification {
        characteristic: Characteristic,
        value: Vec<u8>,
    },
    /// The link went down (speaker off, out of range, taken over).
    Dropped,
}

pub type Events = UnboundedReceiver<LinkEvent>;

pub trait Transport: Send + Sync + 'static {
    type Link: Link;

    /// A standing connection request (ADR 0006 Waiting): resolves once the OS has the link up.
    /// May wait indefinitely; the caller cancels it by dropping the future.
    fn connect(
        &self,
        device: &DeviceRef,
    ) -> impl Future<Output = Result<(Self::Link, Events), TransportError>> + Send;

    /// An advert scan of up to `window` to explain Waiting; may stop early once a control
    /// packet arrives. `None` if no scan is possible (radio off, API failure). Never connects.
    fn presence(
        &self,
        device: &DeviceRef,
        window: std::time::Duration,
    ) -> impl Future<Output = Option<Sighting>> + Send;
}

pub trait Link: Send + 'static {
    /// The name the OS knows the device by (e.g. `WOBURN III [LE]`), if any. Used to identify
    /// the model when the Device Information service is absent.
    fn device_name(&self) -> Option<String> {
        None
    }
    fn services(&mut self) -> impl Future<Output = Result<Vec<Uuid>, TransportError>> + Send;
    /// Uncached read.
    fn read(&mut self, ch: Characteristic) -> impl Future<Output = Result<Vec<u8>, TransportError>> + Send;
    /// Write with response.
    fn write(
        &mut self,
        ch: Characteristic,
        value: Vec<u8>,
    ) -> impl Future<Output = Result<(), TransportError>> + Send;
    /// Enables notifications; they arrive on the [`Events`] channel.
    fn subscribe(&mut self, ch: Characteristic) -> impl Future<Output = Result<(), TransportError>> + Send;
    /// Closes every handle so the control slot frees (~4.5 s on Woburn III).
    fn close(self) -> impl Future<Output = ()> + Send;
}
