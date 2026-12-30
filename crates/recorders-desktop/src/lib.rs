#![doc = include_str!("../README.md")]
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

mod bluetooth;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod dbus;
mod hotspot;
mod runtime;
/// Runs the GATT client of Linux over any ATT channel, for the tools of this
/// repository. **Semantic versioning does not cover it.**
#[cfg(any(feature = "_testing", test))]
#[doc(hidden)]
pub mod testing;

use std::sync::Arc;

use recorders_core::{Bluetooth, Hotspot, PlatformError};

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

/// Returns this computer's Wi-Fi adapter.
///
/// It prefers an adapter that is not connected. While a recorder's network is
/// in use, a file records the way back. See [`desktop_recover_network`].
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn desktop_hotspot() -> Arc<dyn Hotspot> {
    Arc::new(hotspot::system())
}

/// Leaves a recorder's network and returns to the earlier one, when a process
/// ended or failed before it could.
///
/// Call it when the application starts, and to retry after
/// [`Event::NetworkNotRestored`](recorders_core::Event::NetworkNotRestored). It
/// succeeds when there is nothing to do, and keeps a network that the user
/// chose since. It fails while any process of this user is on a recorder's
/// network.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub async fn desktop_recover_network() -> Result<(), PlatformError> {
    hotspot::recover().await
}

/// Asks for the Location permission, without which macOS hides the names of
/// Wi-Fi networks. Does nothing on other systems.
///
/// It blocks for up to 30 seconds while the user decides. In an application
/// with a window, call it from a background thread. In a command-line tool,
/// call it from the main thread.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn desktop_request_location() -> Result<(), PlatformError> {
    hotspot::request_location()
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
