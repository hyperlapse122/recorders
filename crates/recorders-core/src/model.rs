use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::Advertisement;

/// A peripheral that a driver recognized.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DiscoveredRecorder {
    /// The product name, such as `Plaud Note Pro`.
    pub model: String,
    /// The serial number or hardware address that the recorder advertises.
    pub serial: String,
    /// Whether the recorder has an owner, when it advertises that.
    pub registered: Option<bool>,
    /// The advertisement that identified the recorder.
    pub advertisement: Advertisement,
}

/// What to do with a recorder that has no owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum IfUnregistered {
    /// Fail with [`RecorderError::NotRegistered`](crate::RecorderError::NotRegistered).
    #[default]
    Fail,
    /// Connect and leave it without an owner. A driver whose recorder cannot
    /// do that fails with `NotRegistered`.
    ConnectAnyway,
    /// Register it to the driver's credentials. This changes the recorder, so
    /// ask the person who holds it first.
    Register,
}

/// What the recorder is doing. A recording that its button started has no
/// identifier until the recorder reports one.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Phase {
    /// No recording is active.
    Idle,
    /// Audio is being recorded.
    Recording {
        /// The [`Recording::id`] it will have.
        id: Option<String>,
    },
    /// A recording is open but paused.
    Paused {
        /// The [`Recording::id`] it will have.
        id: Option<String>,
    },
}

/// The battery state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Battery {
    /// The charge from 0 to 100.
    pub percent: u8,
    /// Whether the recorder is charging, when it reports that.
    pub charging: Option<bool>,
}

/// The recorder's internal storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Storage {
    /// The bytes available for new recordings.
    pub free_bytes: u64,
    /// The total capacity.
    pub total_bytes: u64,
}

/// A snapshot of the recorder. Absent fields were not reported.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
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

/// A recording in the recorder's storage.
///
/// All fields together identify it. An operation on a recording whose listing
/// changed in any of them fails with `RecordingChanged`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Recording {
    /// The name or number that the recorder uses.
    pub id: String,
    /// The size on the recorder, which can differ from the downloaded file.
    pub bytes: u64,
    /// When the recording started.
    ///
    /// The core rounds it and `duration` to milliseconds, because Swift keeps
    /// both as floating-point numbers.
    pub started_at: SystemTime,
    /// The length, when the recorder lists it.
    pub duration: Option<Duration>,
    /// The CRC-32 of the stored bytes, when the recorder lists it.
    pub crc32: Option<u32>,
}

impl Recording {
    /// Rounds the times, so that a recording equals itself after a detour
    /// through Swift.
    pub(crate) fn rounded(mut self) -> Self {
        let round = |time: Duration| {
            let millis = time.saturating_add(Duration::from_micros(500)).as_millis();
            Duration::from_millis(millis.try_into().unwrap_or(u64::MAX))
        };
        if let Ok(time) = self.started_at.duration_since(UNIX_EPOCH) {
            self.started_at = UNIX_EPOCH + round(time);
        }
        self.duration = self.duration.map(round);
        self
    }
}

/// Something that happened on the recorder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Event {
    /// The recording state changed, from this client or the button.
    PhaseChanged {
        /// The new state.
        phase: Phase,
    },
    /// The battery state changed.
    BatteryChanged {
        /// The new state.
        battery: Battery,
    },
    /// Bytes of a running download were written. Unread progress is merged.
    DownloadProgress {
        /// The [`Recording::id`].
        id: String,
        /// The bytes in the local file, including those of an earlier attempt.
        bytes: u64,
        /// The bytes to transfer in total.
        total_bytes: u64,
    },
    /// A deletion was confirmed, even when its caller no longer waits.
    Deleted {
        /// The [`Recording::id`].
        id: String,
    },
    /// A deletion was sent, but not confirmed. List the recordings again after
    /// connecting. A caller that still waits gets `UnknownOutcome` as well.
    DeleteUnconfirmed {
        /// The [`Recording::id`].
        id: String,
    },
    /// The previous Wi-Fi network could not be restored.
    NetworkNotRestored {
        /// The platform's explanation.
        reason: String,
    },
    /// The application read too slowly, and the oldest events are gone.
    Missed {
        /// The number of lost events.
        count: u64,
    },
}
