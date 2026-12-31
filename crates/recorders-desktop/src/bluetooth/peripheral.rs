//! The life of a link. One task opens it, waits for its end, and closes it, so
//! a dropped future of the core never leaves half of a link behind.

use std::sync::{Arc, Mutex, OnceLock};

use recorders_core::{GattProfile, Peripheral, PlatformError, WriteKind, async_trait};
use tokio::sync::{OwnedMutexGuard, oneshot, oneshot::error::TryRecvError};

use crate::{
    failed, lock,
    runtime::{self, Stop, Stopped},
};

/// Held while a peripheral has a link, or closes one.
pub(crate) type Turn = Arc<tokio::sync::Mutex<()>>;
/// Held by the task that carries a link's data. The link ended when it is free.
pub(crate) type Alive = OwnedMutexGuard<()>;

/// Opens links to one peripheral.
#[async_trait]
pub(crate) trait Dial: Send + Sync + 'static {
    /// Connects and subscribes. The future may be dropped at any time. `close`
    /// follows in every case.
    async fn open(
        &self,
        profile: &GattProfile,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError>;

    /// Ends what `open` left behind.
    async fn close(&self);
}

/// An open link.
#[async_trait]
pub(crate) trait Link: Send + Sync + 'static {
    /// The largest value of a write, or an error when the characteristic does
    /// not support this kind.
    fn max_write(&self, kind: WriteKind) -> Result<usize, PlatformError>;

    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Result<(), PlatformError>;

    async fn read(&self, service: &str, characteristic: &str) -> Result<Vec<u8>, PlatformError>;

    /// Losing the future loses no notification.
    async fn receive(&self) -> Result<Vec<u8>, PlatformError>;

    /// Asks the task that carries the data to end.
    fn stop(&self);
}

struct Connection {
    stop: Mutex<Option<Stop>>,
    /// Completes after everything is closed.
    closed: Mutex<Option<Stopped>>,
    link: OnceLock<Arc<dyn Link>>,
}

impl Connection {
    fn stop(&self) {
        lock(&self.stop).take();
    }
}

pub(crate) struct ManagedPeripheral<D> {
    dial: Arc<D>,
    turn: Turn,
    current: Mutex<Option<Arc<Connection>>>,
}

impl<D: Dial> ManagedPeripheral<D> {
    pub(crate) fn new(dial: D, turn: Turn) -> Self {
        Self {
            dial: Arc::new(dial),
            turn,
            current: Mutex::default(),
        }
    }

    fn link(&self) -> Result<Arc<dyn Link>, PlatformError> {
        let current = lock(&self.current);
        let link = current
            .as_ref()
            .and_then(|connection| connection.link.get());
        link.cloned().ok_or(PlatformError::Disconnected)
    }
}

impl<D> Drop for ManagedPeripheral<D> {
    fn drop(&mut self) {
        if let Some(connection) = lock(&self.current).take() {
            connection.stop();
        }
    }
}

/// Stops an attempt to connect when its caller is gone.
struct Attempt(Option<Arc<Connection>>);

impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(connection) = self.0.take() {
            connection.stop();
        }
    }
}

async fn serve<D: Dial>(
    dial: Arc<D>,
    turn: Turn,
    profile: GattProfile,
    connection: Arc<Connection>,
    mut stopped: Stopped,
    opened: oneshot::Sender<Result<(), PlatformError>>,
    _closed: Stop,
) {
    let _turn = turn.lock_owned().await;
    if stopped.try_recv() != Err(TryRecvError::Empty) {
        return;
    }
    let alive = Arc::<tokio::sync::Mutex<()>>::default();
    let held = alive.clone().lock_owned().await;
    let link = tokio::select! {
        biased;
        _ = &mut stopped => Err(PlatformError::Disconnected),
        link = dial.open(&profile, held) => link,
    };
    let result = match link {
        Ok(link) => {
            // Nobody else sets it.
            let _ = connection.link.set(link.clone());
            if opened.send(Ok(())).is_ok() {
                tokio::select! {
                    _ = stopped => (),
                    _ = alive.lock() => (),
                }
            }
            link.stop();
            None
        }
        Err(error) => Some((opened, error)),
    };
    // The system's link must not close under a task that still uses it.
    let _ = alive.lock().await;
    dial.close().await;
    if let Some((opened, error)) = result {
        // Only now, so that a retry does not meet the rest of this attempt.
        let _ = opened.send(Err(error));
    }
}

#[async_trait]
impl<D: Dial> Peripheral for ManagedPeripheral<D> {
    async fn connect(&self, profile: GattProfile) -> Result<(), PlatformError> {
        let (stop, stopped) = runtime::stop();
        let (closing, closed) = runtime::stop();
        let connection = Arc::new(Connection {
            stop: Mutex::new(Some(stop)),
            closed: Mutex::new(Some(closed)),
            link: OnceLock::new(),
        });
        let earlier = lock(&self.current).replace(connection.clone());
        if let Some(earlier) = earlier {
            earlier.stop();
        }
        let mut attempt = Attempt(Some(connection.clone()));
        let (sender, opened) = oneshot::channel();
        runtime::handle().spawn(serve(
            self.dial.clone(),
            self.turn.clone(),
            profile,
            connection,
            stopped,
            sender,
            closing,
        ));
        opened.await.unwrap_or(Err(PlatformError::Disconnected))?;
        attempt.0 = None;
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), PlatformError> {
        let Some(connection) = lock(&self.current).take() else {
            return Ok(());
        };
        connection.stop();
        // Not for the turn, which a newer link of this peripheral may have.
        let closed = lock(&connection.closed).take();
        if let Some(closed) = closed {
            let _ = closed.await;
        }
        Ok(())
    }

    async fn max_write(&self, kind: WriteKind) -> Result<u32, PlatformError> {
        Ok(self.link()?.max_write(kind)? as u32)
    }

    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Result<(), PlatformError> {
        let link = self.link()?;
        let most = link.max_write(kind)?;
        if data.len() > most {
            return Err(failed(format!(
                "a value of {} bytes does not fit into {most}",
                data.len()
            )));
        }
        runtime::finish(async move { link.write(data, kind).await }).await
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let link = self.link()?;
        link.receive().await
    }

    async fn read(
        &self,
        service: String,
        characteristic: String,
    ) -> Result<Vec<u8>, PlatformError> {
        let link = self.link()?;
        runtime::finish(async move { link.read(&service, &characteristic).await }).await
    }
}
