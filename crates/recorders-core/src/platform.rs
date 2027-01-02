use std::{fmt, sync::Arc, time::Duration};

use async_trait::async_trait;

use crate::{PlatformError, Recording};

/// One manufacturer-specific section of an advertisement.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ManufacturerData {
    /// The company identifier, already converted from little-endian.
    pub company: u16,
    /// The bytes after the company identifier.
    pub data: Vec<u8>,
}

/// What a scan learned about one peripheral.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Advertisement {
    /// The platform's handle, for [`Bluetooth::peripheral`]. CoreBluetooth
    /// hides hardware addresses, so this is not a serial number.
    pub peripheral: String,
    /// The advertised name.
    pub name: Option<String>,
    /// All manufacturer-specific sections.
    pub manufacturer_data: Vec<ManufacturerData>,
    /// The signal strength in dBm.
    pub rssi: Option<i16>,
}

/// The characteristics that carry a recorder's protocol, as lowercase 128-bit
/// UUID strings.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GattProfile {
    /// The service that contains both characteristics.
    pub service: String,
    /// Carries data from the recorder.
    pub notify: String,
    /// Carries data to the recorder.
    pub write: String,
}

/// Whether the recorder acknowledges a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum WriteKind {
    /// Finish when the recorder acknowledged the value.
    WithResponse,
    /// Finish when the operating system accepted the value.
    WithoutResponse,
}

/// Finds Bluetooth LE peripherals.
///
/// The core calls platform traits outside any async runtime: `scan` from the
/// executor that awaits `discover`, and the rest from its own threads. It drops a call that is no longer needed, which cancels the Swift
/// `Task` or the Kotlin coroutine that runs it.
#[cfg_attr(feature = "uniffi", uniffi::export(rust, foreign))]
#[async_trait]
pub trait Bluetooth: Send + Sync {
    /// Scans for `duration` and returns each peripheral once. Stop the scan
    /// when the call is cancelled.
    ///
    /// `services` are those that some of the wanted recorders advertise. Use
    /// them only where the system demands a filter, such as in the background
    /// on iOS, because they do not cover every recorder.
    async fn scan(
        &self,
        services: Vec<String>,
        duration: Duration,
    ) -> Result<Vec<Advertisement>, PlatformError>;

    /// Returns a peripheral from an advertisement, without connecting it.
    fn peripheral(&self, peripheral: String) -> Result<Arc<dyn Peripheral>, PlatformError>;
}

/// One Bluetooth LE peripheral.
///
/// The core runs at most one `write` or `read` at a time, and one `receive`
/// next to it.
#[cfg_attr(feature = "uniffi", uniffi::export(rust, foreign))]
#[async_trait]
pub trait Peripheral: Send + Sync {
    /// Connects, discovers services, and subscribes to `profile.notify`.
    ///
    /// Return only after the subscription is active, or the first reply is lost.
    async fn connect(&self, profile: GattProfile) -> Result<(), PlatformError>;

    /// Closes the link, or abandons an attempt to connect. The pending
    /// `receive` fails with [`PlatformError::Disconnected`]. Succeeds when
    /// nothing is open.
    async fn disconnect(&self) -> Result<(), PlatformError>;

    /// The largest value that [`write`](Self::write) accepts.
    async fn max_write(&self, kind: WriteKind) -> Result<u32, PlatformError>;

    /// Writes one value to the profile's write characteristic.
    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Result<(), PlatformError>;

    /// Waits for the next notification, without a time limit.
    ///
    /// Queue notifications between calls. Return them in order and unmerged.
    /// Fail with [`PlatformError::Disconnected`] after the link closed and the
    /// queue is empty.
    async fn receive(&self) -> Result<Vec<u8>, PlatformError>;

    /// Reads any characteristic, such as the battery level.
    async fn read(&self, service: String, characteristic: String)
    -> Result<Vec<u8>, PlatformError>;
}

/// The credentials of a recorder's temporary access point.
///
/// It is an object, not a record, so that neither Swift's `print` nor Kotlin's
/// `toString` shows the password.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct HotspotAccess {
    ssid: String,
    password: String,
}

impl HotspotAccess {
    /// Called by a driver with what the recorder sent.
    pub fn new(ssid: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            ssid: ssid.into(),
            password: password.into(),
        }
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl HotspotAccess {
    /// The network name.
    pub fn ssid(&self) -> String {
        self.ssid.clone()
    }

    /// The WPA2 passphrase.
    pub fn password(&self) -> String {
        self.password.clone()
    }
}

impl fmt::Debug for HotspotAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HotspotAccess")
            .field("ssid", &self.ssid)
            .finish_non_exhaustive()
    }
}

/// Moves the computer or phone onto a recorder's Wi-Fi network and back.
#[cfg_attr(feature = "uniffi", uniffi::export(rust, foreign))]
#[async_trait]
pub trait Hotspot: Send + Sync {
    /// Joins the network. Return once new TCP sockets of this process reach
    /// it. On Android that needs `bindProcessToNetwork`.
    async fn join(&self, access: Arc<HotspotAccess>) -> Result<(), PlatformError>;

    /// Returns to the previous network, also after a cancelled or failed
    /// `join`. Succeeds when nothing was joined.
    async fn leave(&self) -> Result<(), PlatformError>;
}

/// The adapter and application state for a single Wi-Fi transfer.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct WifiTransport(pub(crate) Arc<dyn Hotspot>);

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl WifiTransport {
    /// Uses the same adapter for joining and restoring the network.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(hotspot: Arc<dyn Hotspot>) -> Arc<Self> {
        Arc::new(Self(hotspot))
    }
}

/// Chooses the transport for one recording transfer.
///
/// The worker awaits the callback for up to 30 seconds. Do not block the
/// worker or wait for another command on the same recorder. Connections
/// can call the selector concurrently.
#[cfg_attr(feature = "uniffi", uniffi::export(rust, foreign))]
#[async_trait]
pub trait TransportSelector: Send + Sync {
    /// Return `None` for Bluetooth, or a Wi-Fi transport to override the size threshold.
    ///
    /// `remaining_bytes` is the number of bytes the driver still needs. A driver
    /// that copies several recordings over one connection asks once. It then
    /// passes the first recording and the missing bytes of all.
    /// `wifi_available` means the recorder supports Wi-Fi and the client's
    /// network is free to use at the time of the call. The adapter should
    /// join the network only when the core calls [`Hotspot::join`].
    /// A selector error stops this download. [`PlatformError::Disconnected`]
    /// refers to the adapter and leaves the recorder connection open.
    async fn select(
        &self,
        recording: Recording,
        remaining_bytes: u64,
        wifi_available: bool,
    ) -> Result<Option<Arc<WifiTransport>>, PlatformError>;
}

/// UniFFI 0.33 derives the name of a foreign trait's registration symbol after
/// it renamed the trait for Swift, so the generated Swift links against names
/// that do not exist. These aliases provide them. Remove them when UniFFI uses
/// the original name; `testing/run.sh` fails to link without them today.
#[cfg(feature = "uniffi")]
#[allow(unsafe_code)] // For `no_mangle`. The names belong to this crate's namespace.
mod swift_names {
    use super::*;
    use std::ptr::NonNull;

    #[unsafe(no_mangle)]
    extern "C" fn uniffi_recorders_core_fn_init_callback_vtable_recordersbluetooth(
        vtable: NonNull<UniFfiTraitVtableBluetooth>,
    ) {
        uniffi_recorders_core_fn_init_callback_vtable_bluetooth(vtable);
    }

    #[unsafe(no_mangle)]
    extern "C" fn uniffi_recorders_core_fn_init_callback_vtable_recordersperipheral(
        vtable: NonNull<UniFfiTraitVtablePeripheral>,
    ) {
        uniffi_recorders_core_fn_init_callback_vtable_peripheral(vtable);
    }

    #[unsafe(no_mangle)]
    extern "C" fn uniffi_recorders_core_fn_init_callback_vtable_recordershotspot(
        vtable: NonNull<UniFfiTraitVtableHotspot>,
    ) {
        uniffi_recorders_core_fn_init_callback_vtable_hotspot(vtable);
    }

    #[unsafe(no_mangle)]
    extern "C" fn uniffi_recorders_core_fn_init_callback_vtable_recorderstransportselector(
        vtable: NonNull<UniFfiTraitVtableTransportSelector>,
    ) {
        uniffi_recorders_core_fn_init_callback_vtable_transportselector(vtable);
    }
}
