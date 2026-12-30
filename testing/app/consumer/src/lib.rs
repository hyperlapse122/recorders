//! The one library that an application ships.

uniffi::setup_scaffolding!();

recorders::export_bindings!();
toy_driver::uniffi_reexport_scaffolding!();
toy_simulator::uniffi_reexport_scaffolding!();
unrelated::uniffi_reexport_scaffolding!();
