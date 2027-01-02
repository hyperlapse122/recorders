use std::{
    any::{Any, TypeId},
    fmt,
    future::Future,
    path::PathBuf,
    sync::Arc,
};

use futures_lite::future::or;

use crate::{
    CancelToken, DiscoveredRecorder, Download, DownloadOutcome, Event, Load, Operation, Phase,
    RecorderError, Recording, Result, Session, Status, VerifiedCopy, cancel::cancelled, copy,
    worker::Shared,
};

/// A connected recorder. Dropping the last reference disconnects it.
///
/// All methods can be called at any time from any thread. Commands run one
/// after the other. While a download runs, they fail with
/// [`RecorderError::Busy`].
///
/// Cancelling a call never harms the connection. A call that still waits for
/// its turn is withdrawn. A command that already started runs to its end
/// without its caller. A download stops where the recorder accepts the next
/// command.
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct Recorder {
    connection: Arc<Connection>,
    cancel: Option<Arc<CancelToken>>,
    model: String,
    serial: String,
    session: TypeId,
}

impl fmt::Debug for Recorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recorder")
            .field("model", &self.model)
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

/// Closes the connection when the last recorder object that uses it is gone.
struct Connection(Arc<Shared>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl Recorder {
    /// The product name.
    pub fn model(&self) -> String {
        self.model.clone()
    }

    /// The serial number or hardware address.
    pub fn serial(&self) -> String {
        self.serial.clone()
    }

    /// Returns the same connection, with calls that `token` cancels too.
    ///
    /// Only Swift needs it. See [`CancelToken`].
    pub fn with_cancel(&self, token: Arc<CancelToken>) -> Arc<Self> {
        Arc::new(Self {
            cancel: Some(token),
            ..self.clone()
        })
    }

    /// Reads the current state from the recorder.
    pub async fn status(&self) -> Result<Status> {
        self.command(async |session, operation| session.status(operation).await)
            .await
    }

    /// Starts a recording.
    pub async fn start(&self) -> Result<Phase> {
        self.command(async |session, operation| session.start(operation).await)
            .await
    }

    /// Pauses the active recording.
    pub async fn pause(&self) -> Result<Phase> {
        self.command(async |session, operation| session.pause(operation).await)
            .await
    }

    /// Resumes a paused recording.
    pub async fn resume(&self) -> Result<Phase> {
        self.command(async |session, operation| session.resume(operation).await)
            .await
    }

    /// Finishes the active recording.
    pub async fn stop(&self) -> Result<Phase> {
        self.command(async |session, operation| session.stop(operation).await)
            .await
    }

    /// Lists the stored recordings, newest first.
    pub async fn recordings(&self) -> Result<Vec<Recording>> {
        self.command(async |session, operation| copy::recordings(session, operation).await)
            .await
    }

    /// Waits for the next event since the connection was made.
    ///
    /// It never delays another call. Each event goes to one waiting caller, so
    /// read events in one place. Fails with `Disconnected` after the last one.
    ///
    /// In Kotlin, call `ensureActive()` first in a loop. A coroutine that is
    /// already cancelled still takes an event and then loses it.
    pub async fn next_event(&self) -> Result<Event> {
        let events = &self.connection.0.events;
        events.next(self.cancel.as_deref()).await
    }

    /// Copies a recording into an existing directory and verifies it.
    ///
    /// For sync, call [`Self::delete`] with [`Download::copy`] only after the
    /// destination confirms durable storage. Downloading never deletes the
    /// original. Handle deletion errors separately from a failed download.
    ///
    /// Follow it with [`Event::DownloadProgress`]. A cancelled or failed
    /// download keeps its partial file, and the next call resumes it. Transfers
    /// nothing when an earlier call, also of another process, left an intact
    /// copy in the directory under its original name.
    pub async fn download(&self, recording: Recording, directory: String) -> Result<Arc<Download>> {
        let outcomes = self.download_all(vec![recording], directory).await?;
        let outcome = outcomes.first().ok_or(RecorderError::RecordingChanged)?;
        outcome.download()
    }

    /// Copies several recordings into an existing directory and verifies them.
    ///
    /// Each one is treated as by [`Self::download`]. A driver can use a single
    /// Wi-Fi connection for all of them, which saves joining the recorder's
    /// network again for each.
    ///
    /// Returns one outcome for each recording, in order, and only one for a
    /// recording that is listed twice. A recording that fails does not stop the
    /// others. The call itself fails when it is cancelled, when the connection
    /// ends, or when nothing could start. Finished files then stay in the
    /// directory, and the next call returns them without a transfer.
    pub async fn download_all(
        &self,
        recordings: Vec<Recording>,
        directory: String,
    ) -> Result<Vec<Arc<DownloadOutcome>>> {
        let serial = self.serial.clone();
        let directory = PathBuf::from(directory);
        self.connection
            .0
            .call(
                Load::Transfer,
                self.cancel.clone(),
                async move |session, context, operation| {
                    context.take_not_restored();
                    let copied = copy::download_all(
                        session, context, operation, &serial, recordings, &directory,
                    )
                    .await;
                    context.leave().await;
                    let network_not_restored = context.take_not_restored();
                    let outcome = |(recording, copy): (Recording, Result<VerifiedCopy>)| {
                        let result = copy.map(|copy| {
                            Arc::new(Download {
                                copy: Arc::new(copy),
                                network_not_restored: network_not_restored.clone(),
                            })
                        });
                        Arc::new(DownloadOutcome { recording, result })
                    };
                    Ok(copied?.into_iter().map(outcome).collect())
                },
            )
            .await
    }

    /// Deletes a recording from the recorder and confirms that it is gone.
    ///
    /// First compares the listing and the local file with `copy`. Succeeds
    /// when the recording is already gone. Cancelling prevents the deletion
    /// until the command is sent. After that, [`Event::Deleted`] or
    /// [`Event::DeleteUnconfirmed`] tells the outcome to an application that
    /// stopped waiting.
    pub async fn delete(&self, copy: Arc<VerifiedCopy>) -> Result<()> {
        let serial = self.serial.clone();
        self.connection
            .0
            .call(
                Load::Command,
                self.cancel.clone(),
                async move |session, context, operation| {
                    copy::delete(session, context, operation, &serial, &copy).await?;
                    Ok(())
                },
            )
            .await
    }

    /// Stops the running call, closes the link, and waits until both are done.
    ///
    /// Calls that did not finish fail with `Disconnected`. A deletion that was
    /// already sent is confirmed first.
    pub async fn disconnect(&self) {
        self.connection.0.close();
        self.connection.0.ended().await;
    }
}

/// For device crates.
impl Recorder {
    pub(crate) fn new(
        shared: Arc<Shared>,
        discovered: &DiscoveredRecorder,
        session: TypeId,
    ) -> Self {
        Self {
            connection: Arc::new(Connection(shared)),
            cancel: None,
            model: discovered.model.clone(),
            serial: discovered.serial.clone(),
            session,
        }
    }

    /// Whether this recorder's driver uses `S` as its session.
    pub fn is<S: Session>(&self) -> bool {
        self.session == TypeId::of::<S>()
    }

    /// Runs a device-only feature on the connection's thread, under the same
    /// rules as the common calls.
    pub async fn run<S: Session, T: Send + 'static>(
        &self,
        load: Load,
        call: impl AsyncFnOnce(&mut S, &Operation) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.connection
            .0
            .call(
                load,
                self.cancel.clone(),
                async move |session, _, operation| match (session as &mut dyn Any)
                    .downcast_mut::<S>()
                {
                    Some(session) => call(session, operation).await,
                    None => Err(RecorderError::Unsupported {
                        reason: "this recorder has another driver".into(),
                    }),
                },
            )
            .await
    }

    /// Awaits `future`, which must be safe to drop, until the token of
    /// [`with_cancel`](Self::with_cancel) is cancelled.
    ///
    /// For device-only features that wait without occupying the connection.
    pub async fn unless_cancelled<T>(&self, future: impl Future<Output = Result<T>>) -> Result<T> {
        or(future, async {
            cancelled(self.cancel.as_deref()).await;
            Err(RecorderError::Cancelled)
        })
        .await
    }

    async fn command<T: Send + 'static>(
        &self,
        call: impl AsyncFnOnce(&mut dyn Session, &Operation) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.connection
            .0
            .call(
                Load::Command,
                self.cancel.clone(),
                async move |session, _, operation| call(session, operation).await,
            )
            .await
    }
}
