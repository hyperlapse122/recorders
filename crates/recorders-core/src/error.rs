/// The result of a recorder operation.
pub type Result<T> = std::result::Result<T, RecorderError>;

/// Why a recorder operation failed.
///
/// The variants separate the failures that need a different response from the
/// caller. `reason` only helps a person diagnose the failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum RecorderError {
    /// The connection is over. Connect again.
    #[error("the recorder is disconnected: {reason}")]
    Disconnected {
        /// What closed the connection.
        reason: String,
    },
    /// The recorder did not answer in time. This ends the connection, because
    /// a late answer could be mistaken for the answer to another command.
    #[error("the recorder did not reply")]
    NoReply,
    /// The operating system or the user refused access to Bluetooth or Wi-Fi.
    #[error("permission denied: {reason}")]
    PermissionDenied {
        /// What was refused.
        reason: String,
    },
    /// The recorder rejected the credentials.
    #[error("the recorder rejected the credentials")]
    Unauthorized,
    /// The recorder has no owner, and the caller did not allow for that.
    #[error("the recorder is not registered to an owner")]
    NotRegistered,
    /// A transfer or a recording occupies the recorder.
    #[error("the recorder is busy")]
    Busy,
    /// The caller cancelled the operation. The connection is still usable.
    #[error("the operation was cancelled")]
    Cancelled,
    /// The recording is gone or differs from the listed one. List recordings again.
    #[error("the recording changed or no longer exists")]
    RecordingChanged,
    /// The local file is gone or differs from the verified one. Download it
    /// again. Nothing was deleted.
    #[error("the local copy changed or no longer exists")]
    CopyChanged,
    /// A destructive command was sent, but its effect was not confirmed. This
    /// ends the connection. Connect and list recordings before you retry.
    #[error("the outcome is unknown; check the recorder before retrying")]
    UnknownOutcome,
    /// The device, firmware, or platform does not support the operation.
    #[error("not supported: {reason}")]
    Unsupported {
        /// What is missing.
        reason: String,
    },
    /// The caller supplied an invalid value.
    #[error("invalid input: {reason}")]
    InvalidInput {
        /// What is wrong with it.
        reason: String,
    },
    /// The recorder sent data that violates its protocol, or a file is corrupt.
    #[error("invalid data: {reason}")]
    InvalidData {
        /// What is wrong with it.
        reason: String,
    },
    /// The recorder refused a well-formed command.
    #[error("the recorder refused the command: {reason}")]
    Refused {
        /// The recorder's explanation.
        reason: String,
    },
    /// A Bluetooth, Wi-Fi, or network operation failed.
    #[error("platform failure: {reason}")]
    Platform {
        /// The platform's explanation.
        reason: String,
    },
    /// A local file operation failed.
    #[error("storage failure: {reason}")]
    Storage {
        /// The operating system's explanation.
        reason: String,
    },
}

impl RecorderError {
    /// Whether the connection cannot be trusted after this error.
    pub(crate) fn ends_connection(&self) -> bool {
        matches!(
            self,
            Self::Disconnected { .. } | Self::NoReply | Self::UnknownOutcome
        )
    }

    /// Whether the other recordings of a download cannot go on either.
    pub(crate) fn stops_download(&self) -> bool {
        *self == Self::Cancelled || self.ends_connection()
    }
}

impl From<PlatformError> for RecorderError {
    fn from(error: PlatformError) -> Self {
        match error {
            PlatformError::Disconnected => Self::Disconnected {
                reason: "the link closed".into(),
            },
            PlatformError::PermissionDenied { reason } => Self::PermissionDenied { reason },
            PlatformError::Failed { reason } => Self::Platform { reason },
        }
    }
}

/// How an implementation of a platform trait reports a failure.
///
/// Any other exception or error that Swift or Kotlin code throws becomes
/// [`Failed`](Self::Failed).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum PlatformError {
    /// The link closed or was never open.
    #[error("the link is closed")]
    Disconnected,
    /// The operating system or the user refused access.
    #[error("permission denied: {reason}")]
    PermissionDenied {
        /// What was refused.
        reason: String,
    },
    /// Anything else.
    #[error("{reason}")]
    Failed {
        /// The platform's explanation.
        reason: String,
    },
}

#[cfg(feature = "uniffi")]
impl From<uniffi::UnexpectedUniFFICallbackError> for PlatformError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed {
            reason: error.reason,
        }
    }
}
