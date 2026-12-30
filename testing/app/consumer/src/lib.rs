//! The one library that an application ships.

uniffi::setup_scaffolding!();

recorders_core::uniffi_reexport_scaffolding!();
recorders_plaud::uniffi_reexport_scaffolding!();
recorders_genspark::uniffi_reexport_scaffolding!();
toy_driver::uniffi_reexport_scaffolding!();
toy_simulator::uniffi_reexport_scaffolding!();
unrelated::uniffi_reexport_scaffolding!();
