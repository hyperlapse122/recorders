use std::{any::Any, fmt, path::Path, sync::Arc};

use async_trait::async_trait;

use crate::{
    Advertisement, Context, DiscoveredRecorder, FetchQueue, IfUnregistered, Operation, Partial,
    Phase, Recording, Result, Status,
};

/// A family of recorders, together with the owner's credentials.
///
/// A device crate exports a function that returns one. Applications pass it to
/// [`RecorderClient`](crate::RecorderClient).
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct Driver(pub(crate) Arc<dyn DeviceDriver>);

impl Driver {
    /// Wraps a device crate's implementation.
    pub fn new(driver: impl DeviceDriver) -> Arc<Self> {
        Arc::new(Self(Arc::new(driver)))
    }
}

impl fmt::Debug for Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Driver").finish_non_exhaustive()
    }
}

/// What an advertisement says about a recorder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The product name.
    pub model: String,
    /// The serial number or hardware address.
    pub serial: String,
    /// Whether the recorder has an owner, when it advertises that.
    pub registered: Option<bool>,
}

/// Recognizes and connects one family of recorders. Device crates implement it.
#[async_trait(?Send)]
pub trait DeviceDriver: Send + Sync + 'static {
    /// Reads an advertisement. Returns `None` for any other peripheral.
    fn identify(&self, advertisement: &Advertisement) -> Option<Identity>;

    /// The GATT services that its recorders advertise, as lowercase 128-bit
    /// UUID strings. See [`Bluetooth::scan`](crate::Bluetooth::scan).
    fn advertised_services(&self) -> Vec<String> {
        Vec::new()
    }

    /// Connects and authenticates. It may open the link several times.
    async fn connect(
        &self,
        context: Context,
        recorder: DiscoveredRecorder,
        if_unregistered: IfUnregistered,
        operation: &Operation,
    ) -> Result<Box<dyn Session>>;
}

/// The protocol state of one connected recorder. Device crates implement it.
///
/// All methods run on the connection's own thread, one at a time, and are
/// never dropped halfway while the connection lives. They may block for file
/// access and cryptography. `NoReply`, `Disconnected`, and `UnknownOutcome`
/// end the connection.
///
/// Only `listen`, `fetch`, and `fetch_all` are asked to stop when a caller cancels. The
/// other methods run to their end, so give each of their waits a deadline.
#[async_trait(?Send)]
pub trait Session: Any {
    /// Handles what the recorder sends while no call runs, and emits events.
    ///
    /// Stop with an error when `operation` has to stop. The core then runs the
    /// next call and listens again. Finish an exchange that `listen` itself
    /// started with [`Operation::wind_down`] first.
    async fn listen(&mut self, operation: &Operation) -> Result<()>;

    /// Reads the current state from the recorder.
    async fn status(&mut self, operation: &Operation) -> Result<Status>;

    /// Starts a recording.
    async fn start(&mut self, operation: &Operation) -> Result<Phase>;

    /// Pauses the active recording.
    async fn pause(&mut self, operation: &Operation) -> Result<Phase>;

    /// Resumes a paused recording.
    async fn resume(&mut self, operation: &Operation) -> Result<Phase>;

    /// Finishes the active recording.
    async fn stop(&mut self, operation: &Operation) -> Result<Phase>;

    /// Lists the stored recordings, newest first.
    async fn recordings(&mut self, operation: &Operation) -> Result<Vec<Recording>>;

    /// Transfers the bytes from [`Partial::offset`] on into `partial`.
    ///
    /// When the operation has to stop, end the exchange with
    /// [`Operation::wind_down`] and return the error. The core keeps the
    /// partial file and passes it again next time.
    async fn fetch(
        &mut self,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()>;

    /// Transfers every recording of `queue`.
    ///
    /// The core calls this for each download, also for a single recording. By
    /// default it calls [`fetch`](Self::fetch) for one after the other.
    /// Override it when several recordings can share something expensive, such
    /// as a Wi-Fi connection, and end that before you return.
    ///
    /// An error that this method returns fails the whole call. Give the failure
    /// of one recording to [`FetchQueue::finish`].
    async fn fetch_all(&mut self, queue: &mut FetchQueue, operation: &Operation) -> Result<()> {
        while let Some((recording, partial)) = queue.current() {
            let fetched = self.fetch(recording, partial, operation).await;
            queue.finish(fetched)?;
        }
        Ok(())
    }

    /// Turns the complete `partial` file into the file for the application at
    /// `output`, and returns its file name extension.
    ///
    /// Decrypt or convert it as needed, and leave `partial` as it is. The core
    /// already compared the CRC-32 when the recording has one. **Without one,
    /// only this method can notice damaged data**, and the original may be
    /// deleted after it succeeds. Fail with `InvalidData` to make the next
    /// download start over.
    fn finish(
        &mut self,
        recording: &Recording,
        partial: &Path,
        output: &Path,
    ) -> Result<&'static str>;

    /// Sends the command that deletes a recording, and waits for the reply.
    ///
    /// The core checks the listing and the local copy before this call, and
    /// confirms the deletion after it. Fail with `Refused`, `Busy`, or
    /// `Unsupported` only when nothing was deleted.
    async fn delete(&mut self, recording: &Recording, operation: &Operation) -> Result<()>;
}
