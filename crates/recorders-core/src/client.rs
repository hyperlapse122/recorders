use std::{
    cmp::Reverse,
    collections::BTreeSet,
    fmt,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

use futures_lite::future::or;

use crate::{
    Advertisement, Bluetooth, CancelToken, Clock, Context, DiscoveredRecorder, Driver, Hotspot,
    IfUnregistered, Recorder, RecorderError, Result, SystemClock,
    cancel::cancelled,
    lock,
    worker::{Connect, Shared},
};

/// How much longer than requested a scan may take.
const SCAN_GRACE: Duration = Duration::from_secs(10);

/// Finds and connects recorders with one set of platform services and drivers.
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct RecorderClient {
    bluetooth: Arc<dyn Bluetooth>,
    hotspot: Option<Arc<dyn Hotspot>>,
    /// Whether a connection uses the hotspot. There is only one network.
    network: Arc<AtomicBool>,
    drivers: Vec<Arc<Driver>>,
    clock: Arc<dyn Clock>,
    connected: Arc<Mutex<BTreeSet<String>>>,
    cancel: Option<Arc<CancelToken>>,
}

impl fmt::Debug for RecorderClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecorderClient").finish_non_exhaustive()
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl RecorderClient {
    /// Creates a client. Without a `hotspot`, everything uses Bluetooth.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(
        bluetooth: Arc<dyn Bluetooth>,
        hotspot: Option<Arc<dyn Hotspot>>,
        drivers: Vec<Arc<Driver>>,
    ) -> Arc<Self> {
        Self::with_clock(
            bluetooth,
            hotspot,
            drivers,
            Arc::new(SystemClock::default()),
        )
    }

    /// Returns the same client, with calls that `token` cancels too. The
    /// recorders that it connects do not keep the token.
    ///
    /// Only Swift needs it. See [`CancelToken`].
    pub fn with_cancel(&self, token: Arc<CancelToken>) -> Arc<Self> {
        Arc::new(Self {
            cancel: Some(token),
            ..self.clone()
        })
    }

    /// Scans once and returns the known recorders, strongest signal first.
    pub async fn discover(&self, duration: Duration) -> Result<Vec<DiscoveredRecorder>> {
        let services: BTreeSet<_> = self
            .drivers
            .iter()
            .flat_map(|driver| driver.0.advertised_services())
            .collect();
        let services = services.into_iter().collect();
        let scan = async { Ok(self.bluetooth.scan(services, duration).await?) };
        let stopped = async {
            cancelled(self.cancel.as_deref()).await;
            Err(RecorderError::Cancelled)
        };
        let limit = self
            .clock
            .now()
            .saturating_add(duration)
            .saturating_add(SCAN_GRACE);
        let overdue = async {
            self.clock.sleep_until(limit).await;
            Err(RecorderError::Platform {
                reason: "the platform did not finish the scan".into(),
            })
        };
        let advertisements = or(scan, or(stopped, overdue)).await?;
        let mut found: Vec<_> = advertisements
            .into_iter()
            .filter_map(|advertisement| Some(self.identify(advertisement)?.1))
            .collect();
        found.sort_by_key(|recorder| Reverse(recorder.advertisement.rssi));
        Ok(found)
    }

    /// Connects and authenticates.
    ///
    /// Fails with `Busy` while this client is still connected to the recorder.
    pub async fn connect(
        &self,
        recorder: DiscoveredRecorder,
        if_unregistered: IfUnregistered,
    ) -> Result<Arc<Recorder>> {
        let (driver, recorder) =
            self.identify(recorder.advertisement)
                .ok_or_else(|| RecorderError::Unsupported {
                    reason: "no driver knows this recorder".into(),
                })?;
        let lease = Lease::new(&self.connected, &recorder.advertisement.peripheral)?;
        let shared = Arc::<Shared>::default();
        let context = Context::new(
            self.bluetooth.clone(),
            self.hotspot.clone(),
            self.network.clone(),
            self.clock.clone(),
            shared.events.clone(),
        );
        Connect {
            driver: driver.0.clone(),
            context,
            clock: self.clock.clone(),
            shared,
            recorder,
            if_unregistered,
            lease: Some(lease),
        }
        .start(self.cancel.clone())
        .await
    }
}

impl RecorderClient {
    /// Creates a client that waits on another clock, for tests.
    pub fn with_clock(
        bluetooth: Arc<dyn Bluetooth>,
        hotspot: Option<Arc<dyn Hotspot>>,
        drivers: Vec<Arc<Driver>>,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            bluetooth,
            hotspot,
            network: Arc::default(),
            drivers,
            clock,
            connected: Arc::default(),
            cancel: None,
        })
    }

    fn identify(&self, advertisement: Advertisement) -> Option<(&Driver, DiscoveredRecorder)> {
        let (driver, identity) = self
            .drivers
            .iter()
            .find_map(|driver| Some((driver, driver.0.identify(&advertisement)?)))?;
        let recorder = DiscoveredRecorder {
            model: identity.model,
            serial: identity.serial,
            registered: identity.registered,
            advertisement,
        };
        Some((driver, recorder))
    }
}

/// The right to use one peripheral, because two connections would read each
/// other's notifications.
pub(crate) struct Lease {
    connected: Arc<Mutex<BTreeSet<String>>>,
    peripheral: String,
}

impl Lease {
    fn new(connected: &Arc<Mutex<BTreeSet<String>>>, peripheral: &str) -> Result<Self> {
        if !lock(connected).insert(peripheral.to_owned()) {
            return Err(RecorderError::Busy);
        }
        Ok(Self {
            connected: connected.clone(),
            peripheral: peripheral.to_owned(),
        })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        lock(&self.connected).remove(&self.peripheral);
    }
}
