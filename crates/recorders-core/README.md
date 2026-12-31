# recorders-core

The async API that every driver in [`recorders`](https://crates.io/crates/recorders) shares. It needs no async runtime and contains no device or Bluetooth code.

Depend on this crate directly to write a driver for another recorder, or to supply Bluetooth or Wi-Fi on a platform that `recorders` does not cover. Applications use `recorders`.

## Swift and Kotlin

The `uniffi` feature exports the API through UniFFI. Build one library in your application that depends on this crate, and generate the bindings from that library.

- Swift names start with `Recorders`, because all bindings share one Swift module. Kotlin names are the Rust names.
- Cancelling a Kotlin coroutine cancels the call. UniFFI does not forward the cancellation of a Swift `Task`, so copy `swift/RecordersCancellation.swift` next to the bindings and call `try await recorder.cancellable { try await $0.download(…) }`.

## Drivers

Implement `DeviceDriver` and `Session`. The core owns the thread, the queue, the files, and the checks before and after a deletion. A driver only exchanges messages.

UniFFI 0.33 has limits that shape the device-only features you export:

- Return errors from functions, not from constructors, and put no object in an exported record. Both generate invalid Swift for renamed types.
- Copy the names in this crate's `uniffi.toml` into yours. UniFFI looks there for a core type inside `Option` or `Vec`.
