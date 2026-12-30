#![cfg_attr(
    all(feature = "plaud", feature = "genspark"),
    doc = include_str!("../README.md")
)]
#![cfg_attr(
    not(all(feature = "plaud", feature = "genspark")),
    doc = "Connects to AI voice recorders. See the README."
)]

pub use recorders_core::*;

/// Bluetooth and Wi-Fi of a computer. Not available on iOS and Android.
#[cfg(all(
    feature = "desktop",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
pub use recorders_desktop as desktop;
/// The Genspark SecondBrain Note.
#[cfg(feature = "genspark")]
pub use recorders_genspark as genspark;
/// The Plaud Note Pro.
#[cfg(feature = "plaud")]
pub use recorders_plaud as plaud;

/// Keeps the exported functions of all selected crates in your library.
///
/// Call it once, at the top level of the crate that becomes the application's
/// library, next to `uniffi::setup_scaffolding!()`.
#[cfg(feature = "uniffi")]
#[macro_export]
macro_rules! export_bindings {
    () => {
        $crate::__core!();
        $crate::__desktop!();
        $crate::__genspark!();
        $crate::__plaud!();
    };
}

#[cfg(feature = "uniffi")]
#[doc(hidden)]
pub use recorders_core::uniffi_reexport_scaffolding as __core;

#[cfg(all(
    feature = "uniffi",
    feature = "desktop",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
#[doc(hidden)]
pub use recorders_desktop::uniffi_reexport_scaffolding as __desktop;

#[cfg(all(feature = "uniffi", feature = "genspark"))]
#[doc(hidden)]
pub use recorders_genspark::uniffi_reexport_scaffolding as __genspark;

#[cfg(all(feature = "uniffi", feature = "plaud"))]
#[doc(hidden)]
pub use recorders_plaud::uniffi_reexport_scaffolding as __plaud;

#[cfg(all(
    feature = "uniffi",
    not(all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))
))]
#[doc(hidden)]
pub use __nothing as __desktop;

#[cfg(all(feature = "uniffi", not(feature = "genspark")))]
#[doc(hidden)]
pub use __nothing as __genspark;

#[cfg(all(feature = "uniffi", not(feature = "plaud")))]
#[doc(hidden)]
pub use __nothing as __plaud;

#[cfg(feature = "uniffi")]
#[doc(hidden)]
#[macro_export]
macro_rules! __nothing {
    () => {};
}
