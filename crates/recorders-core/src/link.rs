use std::{fmt, time::Duration};

use uuid::Uuid;

use crate::{CancelToken, Result};

/// The platform's handle for a Bluetooth peripheral.
///
/// It is meaningful only to the [`Central`] that produced it. CoreBluetooth
/// hides hardware addresses, so this is not a serial number.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PeripheralId(String);

impl PeripheralId {
    /// Wraps a platform handle.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the platform handle.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PeripheralId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One manufacturer-specific section of an advertisement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManufacturerData {
    /// The company identifier, already converted from little-endian.
    pub company: u16,
    /// The bytes after the company identifier.
    pub data: Vec<u8>,
}

/// What a scan learned about one peripheral.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advertisement {
    /// The handle to connect with.
    pub id: PeripheralId,
    /// The advertised name.
    pub name: Option<String>,
    /// All manufacturer-specific sections.
    pub manufacturer_data: Vec<ManufacturerData>,
    /// The signal strength in dBm.
    pub rssi: Option<i16>,
}

/// The characteristics that carry a recorder's protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GattProfile {
    /// The service that contains both characteristics.
    pub service: Uuid,
    /// Carries data from the recorder.
    pub notify: Uuid,
    /// Carries data to the recorder.
    pub write: Uuid,
}

/// Finds and connects Bluetooth LE peripherals.
pub trait Central: Send + Sync {
    /// Scans for `timeout` and returns each peripheral once.
    fn scan(&self, timeout: Duration, cancel: &CancelToken) -> Result<Vec<Advertisement>>;

    /// Connects, discovers services, and subscribes to `profile.notify`.
    ///
    /// Return only after the subscription is active, or the first reply is lost.
    fn connect(&self, id: &PeripheralId, profile: &GattProfile) -> Result<Box<dyn Link>>;
}

/// An open, subscribed connection. Dropping it disconnects.
pub trait Link: Send {
    /// The largest value that [`write`](Self::write) accepts.
    fn max_write(&self) -> usize;

    /// Writes one value to the profile's write characteristic.
    fn write(&mut self, data: &[u8]) -> Result<()>;

    /// Waits for one notification. Returns `None` when `timeout` elapses.
    ///
    /// Return notifications in order and without merging them. Return
    /// [`Error::Disconnected`](crate::Error::Disconnected) after the link
    /// closes and all received notifications are delivered.
    fn receive(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>>;

    /// Reads a characteristic outside the profile, such as the battery level.
    fn read(&mut self, service: Uuid, characteristic: Uuid) -> Result<Vec<u8>>;

    /// The steady clock that `receive` waits with, from any starting point.
    ///
    /// Drivers compute deadlines from it, so a simulated link can run on
    /// simulated time.
    fn elapsed(&self) -> Duration;
}

/// The credentials of a recorder's temporary access point.
#[derive(Clone, PartialEq, Eq)]
pub struct HotspotAccess {
    /// The network name.
    pub ssid: String,
    /// The WPA2 passphrase.
    pub password: String,
}

impl fmt::Debug for HotspotAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HotspotAccess")
            .field("ssid", &self.ssid)
            .finish_non_exhaustive()
    }
}

/// Moves the computer or phone onto a recorder's Wi-Fi network and back.
pub trait Hotspot: Send + Sync {
    /// Joins the network and returns once it has an address.
    fn join(&self, access: &HotspotAccess, cancel: &CancelToken) -> Result<()>;

    /// Returns to the previous network. Succeeds when nothing was joined.
    fn leave(&self) -> Result<()>;
}
