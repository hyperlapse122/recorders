# For agents

- Read `CONTRIBUTING.md` for the checks, and `crates/recorders-core/README.md` with the doc comments of `recorders-core` before you change a driver. They are the contract.
- What all recorders share belongs in `recorders-core`. A driver only exchanges messages.
- A test drives a driver through `RecorderClient` against its simulator in `testing`. A simulator must not import the driver's behavior, only its codecs.
- State in a document whether a fact was measured on a recorder, observed with firmware, or inferred.
- A new exported type needs a `Recorders` prefix in the crate's `uniffi.toml`. A new name in the core goes into every crate's table. `testing/check-swift-names.sh` checks both.
- Before you change `crates/recorders-desktop/src/hotspot`, read `skills/wifi-recovery/SKILL.md`.
