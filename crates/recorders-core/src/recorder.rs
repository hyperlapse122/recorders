use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use crate::{Advertisement, CancelToken, Central, Hotspot, Result};

/// A peripheral that a [`Driver`] recognized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredRecorder {
    /// The advertisement that identified the recorder.
    pub advertisement: Advertisement,
    /// The product name, such as `Plaud Note Pro`.
    pub model: &'static str,
    /// The serial number or hardware address that the recorder advertises.
    pub serial: String,
    /// Whether the recorder has an owner, when it advertises that.
    pub registered: Option<bool>,
}

/// Whether a connection may claim a recorder that has no owner.
///
/// Registration changes the recorder. Ask its owner first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Registration {
    /// Fail with [`Error::RegistrationRequired`](crate::Error::RegistrationRequired).
    #[default]
    Deny,
    /// Register the recorder to the driver's credentials.
    Allow,
}

/// The platform services that a connection uses.
#[derive(Clone)]
pub struct Context {
    /// The Bluetooth central that found the recorder.
    pub central: Arc<dyn Central>,
    /// Enables Wi-Fi transfers on recorders that support them.
    pub hotspot: Option<Arc<dyn Hotspot>>,
}

/// Recognizes and connects one family of recorders.
///
/// A driver holds the owner's credentials.
pub trait Driver: Send + Sync {
    /// Reads an advertisement. Returns `None` for any other peripheral.
    fn identify(&self, advertisement: &Advertisement) -> Option<DiscoveredRecorder>;

    /// Connects and authenticates.
    fn connect(
        &self,
        context: &Context,
        recorder: &DiscoveredRecorder,
        registration: Registration,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Recorder>>;
}

/// Scans once and returns each recorder with the index of the driver that
/// recognized it, strongest signal first.
pub fn discover(
    central: &dyn Central,
    drivers: &[&dyn Driver],
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<Vec<(usize, DiscoveredRecorder)>> {
    let mut found: Vec<_> = central
        .scan(timeout, cancel)?
        .iter()
        .filter_map(|advertisement| {
            drivers
                .iter()
                .enumerate()
                .find_map(|(index, driver)| Some((index, driver.identify(advertisement)?)))
        })
        .collect();
    found.sort_by_key(|(_, recorder)| std::cmp::Reverse(recorder.advertisement.rssi));
    Ok(found)
}

/// What the recorder is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No recording is active.
    Idle,
    /// Audio is being recorded.
    Recording(RecordingId),
    /// A recording is open but paused.
    Paused(RecordingId),
}

/// The battery state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    /// The charge from 0 to 100.
    pub percent: u8,
    /// Whether the recorder is charging, when it reports that.
    pub charging: Option<bool>,
}

/// The recorder's internal storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Storage {
    /// The bytes available for new recordings.
    pub free_bytes: u64,
    /// The total capacity.
    pub total_bytes: u64,
}

/// A snapshot of the recorder. Absent fields were not reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// The name that the owner gave the recorder.
    pub name: Option<String>,
    /// The firmware version in the manufacturer's notation.
    pub firmware: Option<String>,
    /// The battery state.
    pub battery: Option<Battery>,
    /// The storage state.
    pub storage: Option<Storage>,
    /// The recording state.
    pub phase: Phase,
}

/// Identifies a recording on its recorder.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecordingId(String);

impl RecordingId {
    /// Wraps the identifier that a driver uses on the wire.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RecordingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A recording in the recorder's storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    /// The recording's identifier.
    pub id: RecordingId,
    /// The size on the recorder, which can differ from the downloaded file.
    pub bytes: u64,
    /// When the recording started.
    pub started_at: SystemTime,
    /// The length, when the recorder lists it.
    pub duration: Option<Duration>,
}

/// Something that happened on the recorder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// The recording state changed, from this client or the button.
    Phase(Phase),
    /// The battery state changed.
    Battery(Battery),
}

/// How to run a download.
pub struct Download<'a> {
    /// The existing directory that receives the file and its resumable part.
    pub directory: &'a Path,
    /// Stops the download. The part stays on disk, and a later call resumes it.
    pub cancel: &'a CancelToken,
    /// Receives the bytes on disk and the total.
    pub progress: &'a mut dyn FnMut(u64, u64),
}

/// Proof that a playable copy of one recording is on disk.
///
/// Only a driver creates it, after it checks the file. [`Recorder::delete`]
/// requires it, so a recording cannot be deleted before it is copied.
#[derive(Debug)]
pub struct VerifiedCopy {
    recording: Recording,
    path: PathBuf,
}

impl VerifiedCopy {
    /// Called by a driver after it verified the file at `path`.
    pub fn assert_verified(recording: Recording, path: PathBuf) -> Self {
        Self { recording, path }
    }

    /// The recording that was copied.
    pub fn recording(&self) -> &Recording {
        &self.recording
    }

    /// The Ogg Opus file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// A connected recorder. Dropping it disconnects.
pub trait Recorder: Send {
    /// Reads the current state from the recorder.
    fn status(&mut self) -> Result<Status>;

    /// Waits up to `timeout` for an event. Call it regularly while idle, or
    /// unread notifications pile up.
    fn poll(&mut self, timeout: Duration) -> Result<Option<Event>>;

    /// Starts a recording and returns its identifier.
    fn start(&mut self) -> Result<RecordingId>;

    /// Pauses the active recording.
    fn pause(&mut self) -> Result<()>;

    /// Resumes a paused recording.
    fn resume(&mut self) -> Result<()>;

    /// Finishes the active recording.
    fn stop(&mut self) -> Result<()>;

    /// Lists the stored recordings, newest first.
    fn recordings(&mut self) -> Result<Vec<Recording>>;

    /// Copies a recording to an Ogg Opus file and verifies it.
    ///
    /// Returns at once when the directory already holds a verified copy.
    fn download(&mut self, recording: &Recording, request: Download<'_>) -> Result<VerifiedCopy>;

    /// Deletes a recording from the recorder and confirms that it is gone.
    ///
    /// Checks the local file again first.
    fn delete(&mut self, copy: &VerifiedCopy) -> Result<()>;
}
