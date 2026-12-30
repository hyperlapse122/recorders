//! Scanning, and the traits between the core's contract and a system's radio.

#[cfg(any(target_os = "linux", feature = "testing", test))]
pub(crate) mod att;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod bluez;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod central;
#[cfg(target_os = "linux")]
mod l2cap;
pub(crate) mod peripheral;

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use recorders_core::{
    Advertisement, Bluetooth, GattProfile, Peripheral, PlatformError, async_trait,
};
use tokio::time::timeout;

use crate::{
    failed, lock,
    runtime::{self, Stopped},
};
use peripheral::{Alive, Dial, Link, ManagedPeripheral, Turn};

/// The longest that the system may take for one step.
const CONTROL: Duration = Duration::from_secs(8);
/// The longest that ending a scan or a link may take.
const CLOSE: Duration = Duration::from_secs(3);

/// The radio of an operating system.
#[async_trait]
pub(crate) trait Radio: Send + Sync + 'static {
    /// Waits for the permission and an adapter that is on.
    async fn ready(&self) -> Result<(), PlatformError>;

    /// Starts to scan. `stop_scan` follows in every case, also when this
    /// future is dropped.
    async fn start_scan(&self) -> Result<Box<dyn Scan>, PlatformError>;

    async fn stop_scan(&self) -> Result<(), PlatformError>;

    /// Whether `open` can work without another scan.
    async fn is_known(&self, peripheral: &str) -> bool;

    /// Connects and subscribes. `close` follows in every case.
    async fn open(
        &self,
        peripheral: &str,
        profile: &GattProfile,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError>;

    /// Ends the system's connection.
    async fn close(&self, peripheral: &str);
}

/// A running scan.
#[async_trait]
pub(crate) trait Scan: Send {
    /// Waits for news about peripherals that this scan heard.
    async fn next(&mut self) -> Result<Vec<Advertisement>, PlatformError>;
}

pub(crate) struct DesktopBluetooth<R>(Arc<Air<R>>);

struct Air<R> {
    radio: R,
    scanning: tokio::sync::Mutex<()>,
    /// One for each peripheral, because an abandoned link may still be closing
    /// when the core asks for the next one.
    turns: Mutex<HashMap<String, Turn>>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn system() -> DesktopBluetooth<impl Radio> {
    static SYSTEM: std::sync::LazyLock<
        Arc<Air<central::CentralRadio<btleplug::platform::Manager>>>,
    > = std::sync::LazyLock::new(|| {
        let manager = futures_lite::future::block_on(btleplug::platform::Manager::new());
        Air::new(central::CentralRadio::new(
            manager.expect("a manager holds no resources"),
        ))
    });
    DesktopBluetooth(SYSTEM.clone())
}

#[cfg(target_os = "linux")]
pub(crate) fn system() -> DesktopBluetooth<impl Radio> {
    static SYSTEM: std::sync::LazyLock<
        Arc<Air<bluez::Bluez<crate::dbus::SystemBus, l2cap::L2cap>>>,
    > = std::sync::LazyLock::new(|| {
        Air::new(bluez::Bluez::new(crate::dbus::SystemBus, l2cap::L2cap))
    });
    DesktopBluetooth(SYSTEM.clone())
}

impl<R: Radio> DesktopBluetooth<R> {
    pub(crate) async fn ready(&self) -> Result<(), PlatformError> {
        let air = self.0.clone();
        runtime::finish(async move { air.radio.ready().await }).await
    }
}

impl<R: Radio> Air<R> {
    fn new(radio: R) -> Arc<Self> {
        Arc::new(Self {
            radio,
            scanning: tokio::sync::Mutex::default(),
            turns: Mutex::default(),
        })
    }

    /// Scans for `duration`, or until `wanted` was heard. Dropping the future
    /// stops the scan.
    async fn scan(
        self: &Arc<Self>,
        duration: Duration,
        wanted: Option<String>,
    ) -> Result<BTreeMap<String, Advertisement>, PlatformError> {
        let (_stop, stopped) = runtime::stop();
        let air = self.clone();
        runtime::finish(async move { air.run_scan(duration, wanted.as_deref(), stopped).await })
            .await
    }

    async fn run_scan(
        &self,
        duration: Duration,
        wanted: Option<&str>,
        mut stopped: Stopped,
    ) -> Result<BTreeMap<String, Advertisement>, PlatformError> {
        let cancelled = || failed("the scan was cancelled");
        let _turn = tokio::select! {
            biased;
            _ = &mut stopped => return Err(cancelled()),
            turn = self.scanning.lock() => turn,
        };
        let mut heard = BTreeMap::new();
        let listen = async {
            let mut scan = self.radio.start_scan().await?;
            // The user may have needed a while to allow the scan.
            let end = tokio::time::sleep(duration);
            tokio::pin!(end);
            loop {
                let news = tokio::select! {
                    biased;
                    () = &mut end => return Ok(()),
                    news = scan.next() => news?,
                };
                for advertisement in news {
                    let found = Some(advertisement.peripheral.as_str()) == wanted;
                    heard.insert(advertisement.peripheral.clone(), advertisement);
                    if found {
                        return Ok(());
                    }
                }
            }
        };
        let listened = tokio::select! {
            biased;
            _ = &mut stopped => Err(cancelled()),
            listened = listen => listened,
        };
        let ended = timeout(CLOSE, self.radio.stop_scan())
            .await
            .unwrap_or_else(|_| Err(failed("the system did not stop the scan")));
        listened?;
        ended?;
        Ok(heard)
    }
}

#[async_trait]
impl<R: Radio> Bluetooth for DesktopBluetooth<R> {
    // No desktop system demands a filter, and `services` do not cover every recorder.
    async fn scan(
        &self,
        _services: Vec<String>,
        duration: Duration,
    ) -> Result<Vec<Advertisement>, PlatformError> {
        Ok(self.0.scan(duration, None).await?.into_values().collect())
    }

    fn peripheral(&self, peripheral: String) -> Result<Arc<dyn Peripheral>, PlatformError> {
        let turn = lock(&self.0.turns)
            .entry(peripheral.clone())
            .or_default()
            .clone();
        let dial = RadioDial {
            air: self.0.clone(),
            peripheral,
        };
        Ok(Arc::new(ManagedPeripheral::new(dial, turn)))
    }
}

struct RadioDial<R> {
    air: Arc<Air<R>>,
    peripheral: String,
}

#[async_trait]
impl<R: Radio> Dial for RadioDial<R> {
    async fn open(
        &self,
        profile: &GattProfile,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError> {
        if !self.air.radio.is_known(&self.peripheral).await {
            let heard = self
                .air
                .scan(CONTROL, Some(self.peripheral.clone()))
                .await?;
            if !heard.contains_key(&self.peripheral) {
                return Err(failed("the recorder is not in range"));
            }
        }
        self.air.radio.open(&self.peripheral, profile, alive).await
    }

    async fn close(&self) {
        self.air.radio.close(&self.peripheral).await;
    }
}

/// The systems report remembered peripherals that are not on the air as 0, and
/// an unknown strength as 127.
fn signal(rssi: i16) -> Option<i16> {
    (rssi != 0 && rssi != 127).then_some(rssi)
}

#[cfg(test)]
mod tests;
