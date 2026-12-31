//! macOS and Windows, through btleplug.

use std::{
    collections::{HashMap, HashSet},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use btleplug::{
    api::{
        Central, CentralEvent, CentralState, CharPropFlags, Characteristic, Manager,
        Peripheral as _, ScanFilter, ValueNotification, WriteType,
    },
    platform::PeripheralId,
};
use futures_lite::{Stream, StreamExt};
use recorders_core::{
    Advertisement, GattProfile, ManufacturerData, PlatformError, WriteKind, async_trait,
};
use tokio::{sync::mpsc, time::timeout};
use uuid::Uuid;

use super::{
    CLOSE, CONTROL, Radio, Scan,
    peripheral::{Alive, Link},
    signal,
};
use crate::{
    failed, lock,
    runtime::{self, Stop, Stopped},
};

/// How long the system may wait for the user's answer to its first Bluetooth
/// prompt.
const PROMPT: Duration = Duration::from_secs(60);
/// Windows learns the MTU shortly after it connected.
const MTU_WAIT: Duration = Duration::from_secs(2);
const DEFAULT_MTU: u16 = 23;
/// The longest value of an attribute.
const LONGEST: usize = 512;
/// Notifications and the end of a link arrive on two streams. The last
/// notifications may come this much later.
const LAST_NOTIFICATIONS: Duration = Duration::from_millis(100);

type Events = Pin<Box<dyn Stream<Item = CentralEvent> + Send>>;
type Device<M> = <<M as Manager>::Adapter as Central>::Peripheral;

pub(crate) struct CentralRadio<M: Manager>(Arc<Shared<M>>);

struct Shared<M: Manager> {
    manager: M,
    adapter: tokio::sync::Mutex<Option<M::Adapter>>,
    scanning: Mutex<Option<M::Adapter>>,
    open: Mutex<HashMap<String, Device<M>>>,
    /// btleplug drops a peripheral of macOS when its link ends. The old one then
    /// never connects, although it is still listed for a moment.
    spent: Mutex<HashSet<String>>,
}

impl<M: Manager + Send + Sync + 'static> CentralRadio<M> {
    pub(crate) fn new(manager: M) -> Self {
        Self(Arc::new(Shared {
            manager,
            adapter: tokio::sync::Mutex::default(),
            scanning: Mutex::default(),
            open: Mutex::default(),
            spent: Mutex::default(),
        }))
    }

    /// Returns an adapter that is on.
    ///
    /// A cancelled scan must not abandon the user's answer to the prompt, or
    /// each scan would show another one.
    async fn adapter(&self) -> Result<M::Adapter, PlatformError> {
        let shared = self.0.clone();
        runtime::finish(async move { shared.acquire().await }).await
    }

    async fn known(&self, peripheral: &str) -> Option<(M::Adapter, Device<M>)> {
        let adapter = self.0.adapter.lock().await.clone()?;
        let peripherals = step(adapter.peripherals()).await.ok()?;
        let found = peripherals
            .into_iter()
            .find(|candidate| candidate.id().to_string() == peripheral)?;
        Some((adapter, found))
    }
}

impl<M: Manager> Shared<M> {
    async fn acquire(&self) -> Result<M::Adapter, PlatformError> {
        let mut current = self.adapter.lock().await;
        if let Some(adapter) = current.as_ref()
            && matches!(
                step(adapter.adapter_state()).await,
                Ok(CentralState::PoweredOn)
            )
        {
            return Ok(adapter.clone());
        }
        *current = None;
        let limit = if cfg!(target_os = "macos") {
            PROMPT
        } else {
            CONTROL
        };
        let adapters = timeout(limit, self.manager.adapters())
            .await
            .map_err(|_| denied())?
            .map_err(platform_error)?;
        let mut error = failed("this computer has no Bluetooth adapter that is on");
        for adapter in adapters {
            match step(adapter.adapter_state()).await {
                Ok(CentralState::PoweredOn) => return Ok(current.insert(adapter).clone()),
                // CoreBluetooth reports a refused prompt this way.
                Ok(CentralState::Unknown) if cfg!(target_os = "macos") => error = denied(),
                Err(refused @ PlatformError::PermissionDenied { .. }) => error = refused,
                _ => (),
            }
        }
        Err(error)
    }
}

#[async_trait]
impl<M: Manager + Send + Sync + 'static> Radio for CentralRadio<M> {
    async fn ready(&self) -> Result<(), PlatformError> {
        self.adapter().await.map(drop)
    }

    async fn start_scan(&self) -> Result<Box<dyn Scan>, PlatformError> {
        let adapter = self.adapter().await?;
        let events = step(adapter.events()).await?;
        *lock(&self.0.scanning) = Some(adapter.clone());
        step(adapter.start_scan(ScanFilter::default())).await?;
        Ok(Box::new(Hearing {
            shared: self.0.clone(),
            adapter,
            events,
        }))
    }

    async fn stop_scan(&self) -> Result<(), PlatformError> {
        let scanning = lock(&self.0.scanning).take();
        match scanning {
            Some(adapter) => adapter.stop_scan().await.map_err(platform_error),
            None => Ok(()),
        }
    }

    async fn is_known(&self, peripheral: &str) -> bool {
        !lock(&self.0.spent).contains(peripheral) && self.known(peripheral).await.is_some()
    }

    async fn open(
        &self,
        peripheral: &str,
        profile: &GattProfile,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError> {
        let (adapter, device) = self
            .known(peripheral)
            .await
            .ok_or_else(|| failed("the recorder is not in range"))?;
        if cfg!(target_os = "macos") {
            lock(&self.0.spent).insert(peripheral.into());
        }
        let events = step(adapter.events()).await?;
        lock(&self.0.open).insert(peripheral.into(), device.clone());
        step(device.connect_with_timeout(CONTROL)).await?;
        step(device.discover_services()).await?;

        let characteristics = device.characteristics();
        let service = uuid(&profile.service)?;
        let find = |id: &str| {
            let wanted = uuid(id)?;
            characteristics
                .iter()
                .find(|found| found.service_uuid == service && found.uuid == wanted)
                .cloned()
                .ok_or_else(|| failed(format!("the recorder has no characteristic {id}")))
        };
        let write = find(&profile.write)?;
        let notify = find(&profile.notify)?;
        if !notify.properties.contains(CharPropFlags::NOTIFY) {
            return Err(failed(format!(
                "the characteristic {} does not support notifications",
                profile.notify
            )));
        }
        let values = step(device.notifications()).await?;
        step(device.subscribe(&notify)).await?;
        if cfg!(target_os = "windows") {
            let _ = timeout(MTU_WAIT, async {
                while device.mtu() <= DEFAULT_MTU {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
        }

        let (sender, notifications) = mpsc::unbounded_channel();
        let (stop, stopped) = runtime::stop();
        let pump = Pump {
            id: device.id(),
            device: device.clone(),
            notify,
            values,
            events,
            sender,
        };
        runtime::handle().spawn(pump.run(stopped, alive));
        Ok(Arc::new(CentralLink {
            device,
            write,
            notifications: tokio::sync::Mutex::new(notifications),
            stop: Mutex::new(Some(stop)),
        }))
    }

    async fn close(&self, peripheral: &str) {
        let device = lock(&self.0.open).remove(peripheral);
        if let Some(device) = device {
            let _ = timeout(CLOSE, device.disconnect()).await;
        }
    }
}

struct Hearing<M: Manager> {
    shared: Arc<Shared<M>>,
    adapter: M::Adapter,
    events: Events,
}

#[async_trait]
impl<M: Manager + Send + Sync + 'static> Scan for Hearing<M> {
    async fn next(&mut self) -> Result<Vec<Advertisement>, PlatformError> {
        loop {
            let id = match self.events.next().await {
                Some(
                    CentralEvent::DeviceDiscovered(id)
                    | CentralEvent::DeviceUpdated(id)
                    | CentralEvent::ManufacturerDataAdvertisement { id, .. }
                    | CentralEvent::RssiUpdate { id, .. },
                ) => id,
                None | Some(CentralEvent::StateUpdate(CentralState::PoweredOff)) => {
                    return Err(failed("Bluetooth was turned off"));
                }
                Some(_) => continue,
            };
            let Ok(device) = step(self.adapter.peripheral(&id)).await else {
                continue;
            };
            let Ok(Some(properties)) = step(device.properties()).await else {
                continue;
            };
            let Some(rssi) = properties.rssi.and_then(signal) else {
                continue;
            };
            let mut manufacturer_data: Vec<_> = properties
                .manufacturer_data
                .into_iter()
                .map(|(company, data)| ManufacturerData { company, data })
                .collect();
            manufacturer_data.sort_by_key(|section| section.company);
            let peripheral = id.to_string();
            lock(&self.shared.spent).remove(&peripheral);
            return Ok(vec![Advertisement {
                peripheral,
                name: properties.advertisement_name.or(properties.local_name),
                manufacturer_data,
                rssi: Some(rssi),
            }]);
        }
    }
}

/// Moves notifications into a queue without a limit. btleplug drops the oldest
/// of more than 256.
struct Pump<P> {
    id: PeripheralId,
    device: P,
    notify: Characteristic,
    values: Pin<Box<dyn Stream<Item = ValueNotification> + Send>>,
    events: Events,
    sender: mpsc::UnboundedSender<Vec<u8>>,
}

impl<P: btleplug::api::Peripheral> Pump<P> {
    async fn run(mut self, stopped: Stopped, _alive: Alive) {
        tokio::select! {
            biased;
            _ = stopped => {
                let _ = timeout(CLOSE, self.device.unsubscribe(&self.notify)).await;
            }
            () = self.carry() => (),
        }
    }

    async fn carry(&mut self) {
        loop {
            tokio::select! {
                biased;
                value = self.values.next() => match value {
                    Some(value) => self.deliver(value),
                    None => return,
                },
                event = self.events.next() => {
                    let ended = match event {
                        // Windows can report the end of the link before this one.
                        Some(CentralEvent::DeviceDisconnected(peer)) if peer == self.id => {
                            !matches!(step(self.device.is_connected()).await, Ok(true))
                        }
                        Some(CentralEvent::StateUpdate(CentralState::PoweredOff)) | None => true,
                        Some(_) => false,
                    };
                    if ended {
                        break;
                    }
                }
            }
        }
        while let Ok(Some(value)) = timeout(LAST_NOTIFICATIONS, self.values.next()).await {
            self.deliver(value);
        }
    }

    fn deliver(&self, value: ValueNotification) {
        if value.uuid == self.notify.uuid && value.service_uuid == self.notify.service_uuid {
            let _ = self.sender.send(value.value);
        }
    }
}

struct CentralLink<P> {
    device: P,
    write: Characteristic,
    notifications: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    stop: Mutex<Option<Stop>>,
}

impl<P: btleplug::api::Peripheral> CentralLink<P> {
    /// The systems describe a lost link in many ways.
    async fn check<T>(&self, result: Result<T, PlatformError>) -> Result<T, PlatformError> {
        if result.is_err() && matches!(step(self.device.is_connected()).await, Ok(false)) {
            return Err(PlatformError::Disconnected);
        }
        result
    }
}

#[async_trait]
impl<P: btleplug::api::Peripheral + 'static> Link for CentralLink<P> {
    fn max_write(&self, kind: WriteKind) -> Result<usize, PlatformError> {
        let needed = match kind {
            WriteKind::WithResponse => CharPropFlags::WRITE,
            WriteKind::WithoutResponse => CharPropFlags::WRITE_WITHOUT_RESPONSE,
        };
        if !self.write.properties.contains(needed) {
            return Err(failed("the recorder does not support this kind of write"));
        }
        Ok(usize::from(self.device.mtu().max(DEFAULT_MTU) - 3).min(LONGEST))
    }

    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Result<(), PlatformError> {
        let kind = match kind {
            WriteKind::WithResponse => WriteType::WithResponse,
            WriteKind::WithoutResponse => WriteType::WithoutResponse,
        };
        let written = step(self.device.write(&self.write, &data, kind)).await;
        self.check(written).await
    }

    async fn read(&self, service: &str, characteristic: &str) -> Result<Vec<u8>, PlatformError> {
        let (service, wanted) = (uuid(service)?, uuid(characteristic)?);
        let found = self
            .device
            .characteristics()
            .into_iter()
            .find(|found| found.service_uuid == service && found.uuid == wanted)
            .filter(|found| found.properties.contains(CharPropFlags::READ))
            .ok_or_else(|| failed(format!("the recorder does not offer {characteristic}")))?;
        let value = step(self.device.read(&found)).await;
        self.check(value).await
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let mut notifications = self.notifications.lock().await;
        notifications
            .recv()
            .await
            .ok_or(PlatformError::Disconnected)
    }

    fn stop(&self) {
        lock(&self.stop).take();
    }
}

fn uuid(text: &str) -> Result<Uuid, PlatformError> {
    Uuid::parse_str(text).map_err(|_| failed(format!("{text} is not a UUID")))
}

async fn step<T>(future: impl Future<Output = btleplug::Result<T>>) -> Result<T, PlatformError> {
    timeout(CONTROL, future)
        .await
        .map_err(|_| failed("Bluetooth did not answer in time"))?
        .map_err(platform_error)
}

fn denied() -> PlatformError {
    PlatformError::PermissionDenied {
        reason: "allow this application to use Bluetooth in the privacy settings".into(),
    }
}

fn platform_error(error: btleplug::Error) -> PlatformError {
    match error {
        btleplug::Error::PermissionDenied => denied(),
        btleplug::Error::NotConnected | btleplug::Error::DeviceNotFound => {
            PlatformError::Disconnected
        }
        other => failed(other),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
