//! The device-independent API of the `recorders` crates.
//!
//! Three sides meet here:
//!
//! - An application uses [`RecorderClient`] and [`Recorder`].
//! - A platform implements [`Bluetooth`], [`Peripheral`], and [`Hotspot`], in
//!   Rust, Swift, or Kotlin.
//! - A device crate implements [`DeviceDriver`] and [`Session`], in Rust.
//!
//! Each connected recorder owns one thread that polls the driver. The futures
//! that an application awaits only wait for that thread, so any executor can
//! poll them, and dropping one never interrupts a protocol exchange.

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

mod cancel;
mod client;
mod clock;
mod context;
mod copy;
mod driver;
mod error;
mod events;
mod maintenance;
mod model;
mod operation;
mod partial;
mod platform;
mod queue;
mod recorder;
mod worker;

pub use async_trait::async_trait;
pub use cancel::CancelToken;
pub use client::RecorderClient;
pub use clock::{Clock, ManualClock, SystemClock};
pub use context::{Context, Link};
pub use copy::{Download, DownloadOutcome, SourceDigest, VerifiedCopy};
pub use driver::{DeviceDriver, Driver, Identity, Session};
pub use error::{PlatformError, RecorderError, Result};
pub use maintenance::{MaintenanceCapabilities, MaintenanceSupport};
pub use model::{
    Battery, DiscoveredRecorder, Event, IfUnregistered, Phase, Recording, Status, Storage,
};
pub use operation::Operation;
pub use partial::Partial;
pub use platform::{
    Advertisement, Bluetooth, GattProfile, Hotspot, HotspotAccess, ManufacturerData, Peripheral,
    TransportSelector, WifiTransport, WriteKind,
};
pub use queue::FetchQueue;
pub use recorder::Recorder;
pub use worker::Load;

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks a mutex whose data stays valid when a holder panics.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
