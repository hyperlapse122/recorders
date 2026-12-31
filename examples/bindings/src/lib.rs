//! The one native library that the application ships.
//!
//! Add a line for each other UniFFI crate that the application uses.

uniffi::setup_scaffolding!();

recorders::export_bindings!();
toy_driver::uniffi_reexport_scaffolding!();
#[cfg(feature = "simulated")]
toy_simulator::uniffi_reexport_scaffolding!();
