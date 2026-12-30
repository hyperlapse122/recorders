# recorders-core

The types and traits that every driver in [`recorders`](https://crates.io/crates/recorders) shares. It has no operating system, async runtime, or device dependency.

Depend on this crate directly only to write a driver for another recorder or to supply Bluetooth on a platform that `recorders-desktop` does not cover. Applications use `recorders`.
