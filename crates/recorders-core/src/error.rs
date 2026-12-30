use std::io;

/// The result of a recorder operation.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a recorder operation failed.
///
/// The variants separate the failures that need a different response from the
/// caller. Details that only help a person diagnose the failure are in the text.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The link closed or was never open. Connect again.
    #[error("the recorder is disconnected")]
    Disconnected,
    /// The recorder did not answer in time.
    #[error("the recorder did not reply")]
    NoReply,
    /// The operating system or the user refused access to Bluetooth or Wi-Fi.
    #[error("permission denied: {0}")]
    Permission(String),
    /// The recorder rejected the credentials.
    #[error("the recorder rejected the credentials")]
    Unauthorized,
    /// The recorder has no owner and [`Registration::Deny`](crate::Registration::Deny) was given.
    #[error("the recorder is not registered to an owner")]
    RegistrationRequired,
    /// A recording or another operation occupies the recorder.
    #[error("the recorder is busy")]
    Busy,
    /// A [`CancelToken`](crate::CancelToken) stopped the operation.
    #[error("the operation was cancelled")]
    Cancelled,
    /// The recording is gone or differs from the listed one. List recordings again.
    #[error("the recording changed or no longer exists")]
    Changed,
    /// A destructive command was sent, but its outcome was not confirmed.
    /// Check the recorder before repeating the command.
    #[error("the outcome is unknown; check the recorder before retrying")]
    UnknownOutcome,
    /// The device, firmware, or platform does not support the operation.
    #[error("not supported: {0}")]
    Unsupported(String),
    /// The caller supplied an invalid value.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// The recorder sent data that violates its protocol, or a file is corrupt.
    #[error("invalid data: {0}")]
    InvalidData(String),
    /// The recorder refused a well-formed command.
    #[error("the recorder refused the command: {0}")]
    Refused(String),
    /// A local file or network operation failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}
