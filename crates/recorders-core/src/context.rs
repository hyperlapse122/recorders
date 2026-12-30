use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_channel::oneshot;
use futures_lite::future::or;

use crate::{
    Bluetooth, Clock, Event, GattProfile, Hotspot, HotspotAccess, Operation, Peripheral,
    PlatformError, RecorderError, Result, WriteKind, events::EventQueue, lock,
};

/// The longest that one write, read, or disconnect may take.
const LINK_LIMIT: Duration = Duration::from_secs(10);
/// The longest that returning to the previous network may take.
const LEAVE_LIMIT: Duration = Duration::from_secs(30);

struct Inner {
    bluetooth: Arc<dyn Bluetooth>,
    hotspot: Option<Arc<dyn Hotspot>>,
    clock: Arc<dyn Clock>,
    events: Arc<EventQueue>,
    open: Mutex<Option<Arc<dyn Peripheral>>>,
    joined: Mutex<bool>,
    not_restored: Mutex<Option<String>>,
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
        clock: Arc<dyn Clock>,
        events: Arc<EventQueue>,
    ) -> Self {
        Self(Arc::new(Inner {
            bluetooth,
            hotspot,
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

    /// Whether the platform can join a recorder's Wi-Fi network.
    pub fn can_join(&self) -> bool {
        self.0.hotspot.is_some()
    }

    /// Joins a recorder's Wi-Fi network.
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
        operation.check()?;
        *lock(&self.0.joined) = true;
        let join = async { Ok(hotspot.join(Arc::new(access)).await?) };
        self.limited(operation, limit, join).await
    }

    /// Returns to the previous network after a [`join`](Self::join).
    ///
    /// A failure does not fail the operation. The core reports it to the
    /// application.
    pub async fn leave(&self) {
        let Some(hotspot) = &self.0.hotspot else {
            return;
        };
        if !*lock(&self.0.joined) {
            return;
        }
        let leave = async { Ok(hotspot.leave().await?) };
        let left = self
            .limited(&Operation::default(), LEAVE_LIMIT, leave)
            .await;
        // Not earlier: when this future is dropped, the end of the connection tries again.
        *lock(&self.0.joined) = false;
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
