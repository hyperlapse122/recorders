//! Device-independent types and traits for AI voice recorder drivers.
//!
//! Two sides meet here. A platform implements [`Central`] and [`Link`] (and
//! [`Hotspot`] where it can switch Wi-Fi networks). A device crate implements
//! [`Driver`] and [`Recorder`]. Neither side knows about the other.
//!
//! Every call blocks. Run a recorder on one worker thread and stop it from
//! another thread with a [`CancelToken`].

mod cancel;
mod error;
mod link;
mod recorder;

pub use cancel::CancelToken;
pub use error::{Error, Result};
pub use link::{
    Advertisement, Central, GattProfile, Hotspot, HotspotAccess, Link, ManufacturerData,
    PeripheralId,
};
pub use recorder::{
    Battery, Context, DiscoveredRecorder, Download, Driver, Event, Phase, Recorder, Recording,
    RecordingId, Registration, Status, Storage, VerifiedCopy, discover,
};
pub use uuid::Uuid;
