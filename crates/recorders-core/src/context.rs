use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_channel::oneshot;
use futures_lite::future::or;

use crate::{
    Bluetooth, Clock, Event, GattProfile, Hotspot, HotspotAccess, Operation, Peripheral,
    PlatformError, RecorderError, Recording, Result, TransportSelector, WriteKind,
    events::EventQueue, lock,
};

/// The longest that one write, read, or disconnect may take.
const LINK_LIMIT: Duration = Duration::from_secs(10);
const SELECT_LIMIT: Duration = Duration::from_secs(30);
/// The longest that returning to the previous network may take.
const LEAVE_LIMIT: Duration = Duration::from_secs(30);

struct Inner {
    bluetooth: Arc<dyn Bluetooth>,
    hotspot: Option<Arc<dyn Hotspot>>,
    transport_selector: Option<Arc<dyn TransportSelector>>,
    clock: Arc<dyn Clock>,
    events: Arc<EventQueue>,
    open: Mutex<Option<Arc<dyn Peripheral>>>,
    network: Arc<AtomicBool>,
    joined: Mutex<Option<Joined>>,
    not_restored: Mutex<Option<String>>,
}

/// The right to change the network, which all connections of a client share.
struct Joined {
    network: Arc<AtomicBool>,
    hotspot: Arc<dyn Hotspot>,
}

impl Joined {
    fn new(network: &Arc<AtomicBool>, hotspot: Arc<dyn Hotspot>) -> Result<Self> {
        if network.swap(true, Ordering::AcqRel) {
            return Err(RecorderError::Busy);
        }
        Ok(Self {
            network: network.clone(),
            hotspot,
        })
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        self.network.store(false, Ordering::Release);
    }
}

/// What a driver uses to reach the platform. Clones share one connection.
///
/// The core closes the link and restores the network when a driver does not.
#[derive(Clone)]
pub struct Context(Arc<Inner>);

impl Context {
    pub(crate) fn new(
        bluetooth: Arc<dyn Bluetooth>,
        hotspot: Option<Arc<dyn Hotspot>>,
        transport_selector: Option<Arc<dyn TransportSelector>>,
        network: Arc<AtomicBool>,
        clock: Arc<dyn Clock>,
        events: Arc<EventQueue>,
    ) -> Self {
        Self(Arc::new(Inner {
            bluetooth,
            hotspot,
            transport_selector,
            network,
            clock,
            events,
            open: Mutex::default(),
            joined: Mutex::default(),
            not_restored: Mutex::default(),
        }))
    }

    /// The time on the connection's clock.
    pub fn now(&self) -> Duration {
        self.0.clock.now()
    }

    /// Waits, unless the operation has to stop.
    pub async fn sleep(&self, operation: &Operation, duration: Duration) -> Result<()> {
        let deadline = self.now().saturating_add(duration);
        operation
            .race(async {
                self.0.clock.sleep_until(deadline).await;
                Ok(())
            })
            .await
    }

    /// Awaits `future` for at most `limit`, then fails with `NoReply`. Also
    /// drops it when the operation has to stop.
    pub async fn limited<T>(
        &self,
        operation: &Operation,
        limit: Duration,
        future: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let deadline = self.now().saturating_add(limit);
        operation
            .race(or(future, async {
                self.0.clock.sleep_until(deadline).await;
                Err(RecorderError::NoReply)
            }))
            .await
    }

    /// Queues an event for the application.
    pub fn emit(&self, event: Event) {
        self.0.events.push(event);
    }

    /// Opens a link, after closing the one that this connection has open.
    ///
    /// Bluetooth stacks can try to connect forever, so `limit` is required.
    pub async fn open(
        &self,
        operation: &Operation,
        peripheral: &str,
        profile: &GattProfile,
        limit: Duration,
    ) -> Result<Link> {
        self.close().await;
        let peripheral = self.find(operation, peripheral.to_owned(), limit).await?;
        *lock(&self.0.open) = Some(peripheral.clone());
        let connect = async { Ok(peripheral.connect(profile.clone()).await?) };
        if let Err(error) = self.limited(operation, limit, connect).await {
            self.close().await;
            return Err(error);
        }
        Ok(Link {
            context: self.clone(),
            peripheral,
            pending: None,
        })
    }

    /// Asks the platform on another thread, because nothing can interrupt a
    /// call that is not async. The limit is real time: a simulated clock does
    /// not wait for other threads.
    async fn find(
        &self,
        operation: &Operation,
        peripheral: String,
        limit: Duration,
    ) -> Result<Arc<dyn Peripheral>> {
        let bluetooth = self.0.bluetooth.clone();
        let (sender, receiver) = oneshot::channel();
        std::thread::Builder::new()
            .name("recorder-lookup".into())
            .spawn(move || sender.send(bluetooth.peripheral(peripheral)))
            .map_err(|error| RecorderError::Platform {
                reason: error.to_string(),
            })?;
        let found = async {
            let found = receiver.await.map_err(|_| RecorderError::Platform {
                reason: "the platform panicked".into(),
            })?;
            Ok(found?)
        };
        let overdue = async {
            async_io::Timer::after(limit).await;
            Err(RecorderError::NoReply)
        };
        operation.race(or(found, overdue)).await
    }

    /// Closes the open link, if any.
    pub async fn close(&self) {
        let Some(peripheral) = lock(&self.0.open).take() else {
            return;
        };
        // A link that does not close in time is as gone as one that does.
        let _ = self
            .limited(&Operation::default(), LINK_LIMIT, async {
                Ok(peripheral.disconnect().await?)
            })
            .await;
    }

    /// Whether the platform can join a recorder's Wi-Fi network now. It cannot
    /// while another connection of the client uses one.
    pub fn can_join(&self) -> bool {
        self.0.hotspot.is_some() && self.network_available()
    }

    fn network_available(&self) -> bool {
        lock(&self.0.joined).is_some() || !self.0.network.load(Ordering::Acquire)
    }

    /// Chooses Bluetooth or a hotspot for a transfer. Without an application
    /// selector, Wi-Fi requires recorder support, the driver's preference,
    /// and an available default hotspot.
    pub async fn select_transport(
        &self,
        operation: &Operation,
        recording: &Recording,
        remaining_bytes: u64,
        wifi_supported: bool,
        prefer_wifi: bool,
    ) -> Result<Option<Arc<dyn Hotspot>>> {
        operation.check()?;
        let Some(selector) = &self.0.transport_selector else {
            return Ok(if wifi_supported && prefer_wifi && self.can_join() {
                self.0.hotspot.clone()
            } else {
                None
            });
        };
        let wifi_available = wifi_supported && self.network_available();
        let selected = self
            .limited(operation, SELECT_LIMIT, async {
                selector
                    .select(recording.clone(), remaining_bytes, wifi_available)
                    .await
                    .map_err(|error| match error {
                        PlatformError::Disconnected => RecorderError::Platform {
                            reason: "the adapter disconnected during transport selection".into(),
                        },
                        other => other.into(),
                    })
            })
            .await;
        operation.check()?;
        let choice = selected.map_err(|error| match error {
            RecorderError::NoReply => RecorderError::Platform {
                reason: "transport selection timed out".into(),
            },
            error => error,
        })?;
        let Some(wifi) = choice else {
            return Ok(None);
        };

        if !wifi_supported {
            return Err(RecorderError::Unsupported {
                reason: "this recorder does not support Wi-Fi transfers".into(),
            });
        }
        if !self.network_available() {
            return Err(RecorderError::Busy);
        }
        Ok(Some(wifi.0.clone()))
    }

    /// Joins a recorder's Wi-Fi network. Fails with `Busy` while another
    /// connection of the client uses one.
    pub async fn join(
        &self,
        operation: &Operation,
        access: HotspotAccess,
        limit: Duration,
    ) -> Result<()> {
        let Some(hotspot) = &self.0.hotspot else {
            return Err(RecorderError::Unsupported {
                reason: "this platform cannot join Wi-Fi networks".into(),
            });
        };
        self.join_with(operation, hotspot.clone(), access, limit)
            .await
    }

    /// Joins using the selected adapter. The connection keeps the adapter
    /// for [`leave`](Self::leave), including after a failed or cancelled join.
    pub async fn join_with(
        &self,
        operation: &Operation,
        hotspot: Arc<dyn Hotspot>,
        access: HotspotAccess,
        limit: Duration,
    ) -> Result<()> {
        operation.check()?;
        {
            let mut joined = lock(&self.0.joined);
            match joined.as_ref() {
                Some(current) if !Arc::ptr_eq(&current.hotspot, &hotspot) => {
                    return Err(RecorderError::Busy);
                }
                Some(_) => {}
                None => *joined = Some(Joined::new(&self.0.network, hotspot.clone())?),
            }
        }
        let join = async { Ok(hotspot.join(Arc::new(access)).await?) };
        self.limited(operation, limit, join).await
    }

    /// Returns to the previous network after a [`join`](Self::join) or
    /// [`join_with`](Self::join_with).
    ///
    /// A failure does not fail the operation. The core reports it to the
    /// application.
    pub async fn leave(&self) {
        let hotspot = lock(&self.0.joined)
            .as_ref()
            .map(|joined| joined.hotspot.clone());
        let Some(hotspot) = hotspot else {
            return;
        };
        let leave = async { Ok(hotspot.leave().await?) };
        let left = self
            .limited(&Operation::default(), LEAVE_LIMIT, leave)
            .await;
        // Not earlier: when this future is dropped, the end of the connection tries again.
        *lock(&self.0.joined) = None;
        if let Err(error) = left {
            let reason = error.to_string();
            *lock(&self.0.not_restored) = Some(reason.clone());
            self.emit(Event::NetworkNotRestored { reason });
        }
    }

    pub(crate) fn take_not_restored(&self) -> Option<String> {
        lock(&self.0.not_restored).take()
    }
}

type Receive = Pin<Box<dyn Future<Output = std::result::Result<Vec<u8>, PlatformError>> + Send>>;

/// An open link to a recorder.
pub struct Link {
    context: Context,
    peripheral: Arc<dyn Peripheral>,
    /// Outlives a wait that timed out or stopped, so no notification is lost.
    pending: Option<Receive>,
}

impl Link {
    /// The largest value that [`write`](Self::write) accepts.
    pub async fn max_write(&self, kind: WriteKind) -> Result<usize> {
        Ok(self.settled(self.peripheral.max_write(kind)).await? as usize)
    }

    /// Writes one value. A write that started is never cancelled. One that
    /// takes too long closes the link.
    pub async fn write(&self, data: &[u8], kind: WriteKind) -> Result<()> {
        self.settled(self.peripheral.write(data.to_vec(), kind))
            .await
    }

    /// Reads any characteristic, with the same limits as a write.
    pub async fn read(&self, service: &str, characteristic: &str) -> Result<Vec<u8>> {
        self.settled(
            self.peripheral
                .read(service.to_owned(), characteristic.to_owned()),
        )
        .await
    }

    async fn settled<T>(
        &self,
        future: impl Future<Output = std::result::Result<T, PlatformError>>,
    ) -> Result<T> {
        let result = self
            .context
            .limited(&Operation::default(), LINK_LIMIT, async {
                Ok(future.await?)
            })
            .await;
        if matches!(result, Err(RecorderError::NoReply)) {
            self.context.close().await;
            return Err(RecorderError::Disconnected {
                reason: "the platform did not finish a Bluetooth request".into(),
            });
        }
        result
    }

    /// Waits for one notification until `deadline` on the context's clock.
    ///
    /// Returns `None` at the deadline, and fails when the operation has to
    /// stop. Neither loses a notification.
    pub async fn receive(
        &mut self,
        operation: &Operation,
        deadline: Option<Duration>,
    ) -> Result<Option<Vec<u8>>> {
        operation.check()?;
        let peripheral = &self.peripheral;
        let pending = self.pending.get_or_insert_with(|| {
            let peripheral = peripheral.clone();
            Box::pin(async move { peripheral.receive().await })
        });
        let clock = &self.context.0.clock;
        let received = operation
            .race(or(async { Ok(Some(pending.await)) }, async {
                match deadline {
                    Some(deadline) => clock.sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
                Ok(None)
            }))
            .await?;
        let Some(received) = received else {
            return Ok(None);
        };
        self.pending = None;
        Ok(Some(received?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SystemClock;
    use async_trait::async_trait;
    use futures_lite::future::block_on;

    struct Radio;

    #[async_trait]
    impl Bluetooth for Radio {
        async fn scan(
            &self,
            _: Vec<String>,
            _: Duration,
        ) -> std::result::Result<Vec<crate::Advertisement>, PlatformError> {
            Ok(Vec::new())
        }

        fn peripheral(&self, _: String) -> std::result::Result<Arc<dyn Peripheral>, PlatformError> {
            Err(PlatformError::Disconnected)
        }
    }

    #[derive(Default)]
    struct Networks(Mutex<Vec<&'static str>>);

    #[async_trait]
    impl Hotspot for Networks {
        async fn join(&self, _: Arc<HotspotAccess>) -> std::result::Result<(), PlatformError> {
            lock(&self.0).push("join");
            Ok(())
        }

        async fn leave(&self) -> std::result::Result<(), PlatformError> {
            lock(&self.0).push("leave");
            Ok(())
        }
    }

    #[test]
    fn a_connection_cannot_end_the_network_of_another() {
        let networks = Arc::new(Networks::default());
        let network = Arc::default();
        let context = || {
            Context::new(
                Arc::new(Radio),
                Some(networks.clone()),
                None,
                Arc::clone(&network),
                Arc::new(SystemClock::default()),
                Arc::default(),
            )
        };
        let (first, second) = (context(), context());
        let join = |context: &Context| {
            let access = HotspotAccess::new("recorder", "password");
            let operation = Operation::default();
            block_on(context.join(&operation, access, Duration::from_secs(1)))
        };
        assert_eq!(join(&first), Ok(()));
        assert!(first.can_join());
        assert!(!second.can_join());
        assert_eq!(join(&second), Err(RecorderError::Busy));
        block_on(second.leave());
        assert_eq!(*lock(&networks.0), ["join"]);

        block_on(first.leave());
        assert_eq!(join(&second), Ok(()));
        drop(second);
        assert!(first.can_join());
        assert_eq!(*lock(&networks.0), ["join", "leave", "join"]);
    }
}
