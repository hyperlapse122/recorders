#![doc = include_str!("../README.md")]
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

mod bluetooth;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod dbus;
mod runtime;
/// Runs the GATT client of Linux over any ATT channel, for the tools of this
/// repository. **Semantic versioning does not cover it.**
#[cfg(any(feature = "testing", test))]
#[doc(hidden)]
pub mod testing;

use std::sync::Arc;

use recorders_core::{Bluetooth, PlatformError};

/// Returns this computer's Bluetooth LE adapter.
///
/// Nothing happens before the first use. On macOS, the first use asks for the
/// Bluetooth permission. See [`desktop_request_bluetooth`].
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn desktop_bluetooth() -> Arc<dyn Bluetooth> {
    Arc::new(bluetooth::system())
}

/// Waits until Bluetooth can be used, and asks for the permission where the
/// system wants one.
///
/// Call it before the first `discover` on macOS. A scan starts only after the
/// user answered, and `discover` does not wait that long. Fails with
/// [`PlatformError::PermissionDenied`] after a refusal, or after 60 seconds
/// without an answer.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub async fn desktop_request_bluetooth() -> Result<(), PlatformError> {
    bluetooth::system().ready().await
}

/// Shortens the most common error.
fn failed(reason: impl ToString) -> PlatformError {
    PlatformError::Failed {
        reason: reason.to_string(),
    }
}

/// Locks a mutex whose data stays valid when a holder panics.
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
