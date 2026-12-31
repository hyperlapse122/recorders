//! Scanning, and the traits between the core's contract and a system's radio.

#[cfg(any(target_os = "linux", feature = "_testing", test))]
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
    convert::Infallible,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use recorders_core::{
    Advertisement, Bluetooth, GattProfile, Peripheral, PlatformError, async_trait,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;

use crate::{
    failed, lock,
    runtime::{self, Stop, Stopped},
};
use peripheral::{Alive, Dial, Link, ManagedPeripheral, Turn};

/// The longest that the system may take for one step.
const CONTROL: Duration = Duration::from_secs(8);
/// The longest that ending a scan or a link may take.
const CLOSE: Duration = Duration::from_secs(3);
/// How old an advertisement may be for a caller that joins a running scan.
const RECENT: Duration = Duration::from_secs(3);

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

/// What a scan heard. The first one says that it started.
type News = Result<Vec<Advertisement>, PlatformError>;

/// One scan of the system for all callers that want one at the same time.
struct SharedScan {
    id: Uuid,
    is_running: bool,
    /// What it heard last from each peripheral, for a caller that joins.
    heard: HashMap<String, (Instant, Advertisement)>,
    listeners: HashMap<Uuid, mpsc::UnboundedSender<News>>,
    ended: oneshot::Receiver<Result<(), PlatformError>>,
    _stop: Stop,
}

struct Air<R> {
    radio: R,
    /// The scan that callers can join.
    shared_scan: Mutex<Option<SharedScan>>,
    /// Held while the system scans.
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
            shared_scan: Mutex::default(),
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
        runtime::finish(async move { air.listen(duration, wanted.as_deref(), stopped).await }).await
    }

    /// Listens to the running scan, or starts one.
    async fn listen(
        self: &Arc<Self>,
        duration: Duration,
        wanted: Option<&str>,
        mut stopped: Stopped,
    ) -> Result<BTreeMap<String, Advertisement>, PlatformError> {
        let (id, mut news) = self.join_scan();
        let mut heard = BTreeMap::new();
        let listen = async {
            let ended = || failed("the scan ended");
            // The user may have needed a while to allow the scan.
            let mut found = news.recv().await.ok_or_else(ended)??;
            let end = tokio::time::sleep(duration);
            tokio::pin!(end);
            loop {
                for advertisement in found {
                    let is_wanted = Some(advertisement.peripheral.as_str()) == wanted;
                    heard.insert(advertisement.peripheral.clone(), advertisement);
                    if is_wanted {
                        return Ok(());
                    }
                }
                found = tokio::select! {
                    biased;
                    () = &mut end => return Ok(()),
                    found = news.recv() => found.ok_or_else(ended)??,
                };
            }
        };
        let listened = tokio::select! {
            biased;
            _ = &mut stopped => Err(failed("the scan was cancelled")),
            listened = listen => listened,
        };
        let ended = match self.leave_scan(id) {
            Some(ended) => ended.await.unwrap_or(Ok(())),
            None => Ok(()),
        };
        listened?;
        ended?;
        Ok(heard)
    }

    fn join_scan(self: &Arc<Self>) -> (Uuid, mpsc::UnboundedReceiver<News>) {
        let (sender, news) = mpsc::unbounded_channel();
        let id = Uuid::new_v4();
        let mut current = lock(&self.shared_scan);
        let shared = current.get_or_insert_with(|| {
            let (stop, stopped) = runtime::stop();
            let (sender, ended) = oneshot::channel();
            let (air, scan) = (self.clone(), Uuid::new_v4());
            runtime::handle().spawn(async move { air.run_scan(scan, stopped, sender).await });
            SharedScan {
                id: scan,
                is_running: false,
                heard: HashMap::new(),
                listeners: HashMap::new(),
                ended,
                _stop: stop,
            }
        });
        if shared.is_running {
            let recent = shared.heard.values();
            let recent = recent.filter(|(at, _)| at.elapsed() < RECENT);
            let _ = sender.send(Ok(recent.map(|(_, found)| found.clone()).collect()));
        }
        shared.listeners.insert(id, sender);
        (id, news)
    }

    /// Returns what completes at the end of the scan when nobody else listens.
    fn leave_scan(&self, id: Uuid) -> Option<oneshot::Receiver<Result<(), PlatformError>>> {
        let mut current = lock(&self.shared_scan);
        current.as_mut()?.listeners.remove(&id)?;
        let last = current.take_if(|shared| shared.listeners.is_empty())?;
        Some(last.ended)
    }

    /// Tells everybody who listens to `scan`.
    fn announce(&self, scan: Uuid, news: &News) {
        if let Some(shared) = lock(&self.shared_scan).as_mut()
            && shared.id == scan
        {
            shared.is_running = true;
            for found in news.iter().flatten() {
                let entry = (Instant::now(), found.clone());
                shared.heard.insert(found.peripheral.clone(), entry);
            }
            for listener in shared.listeners.values() {
                let _ = listener.send(news.clone());
            }
        }
    }

    async fn hear(&self, id: Uuid) -> Result<Infallible, PlatformError> {
        let mut scan = self.radio.start_scan().await?;
        self.announce(id, &Ok(Vec::new()));
        loop {
            self.announce(id, &Ok(scan.next().await?));
        }
    }

    async fn run_scan(
        &self,
        id: Uuid,
        mut stopped: Stopped,
        ended: oneshot::Sender<Result<(), PlatformError>>,
    ) {
        // An earlier scan may still be ending.
        let _turn = tokio::select! {
            biased;
            _ = &mut stopped => return,
            turn = self.scanning.lock() => turn,
        };
        let failure: Option<PlatformError> = tokio::select! {
            biased;
            _ = &mut stopped => None,
            Err(error) = self.hear(id) => Some(error),
        };
        let stop = timeout(CLOSE, self.radio.stop_scan())
            .await
            .unwrap_or_else(|_| Err(failed("the system did not stop the scan")));
        if let Some(error) = failure {
            self.announce(id, &Err(error));
            lock(&self.shared_scan).take_if(|shared| shared.id == id);
        }
        let _ = ended.send(stop);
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
