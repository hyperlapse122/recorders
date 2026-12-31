# recorders

Rust crates that connect an application to AI voice recorders: find a recorder, control a recording, copy recordings with verification, and delete them. Swift and Kotlin use the same API through [UniFFI](https://mozilla.github.io/uniffi-rs/), on macOS, Linux, Windows, iOS, and Android.

Start with the [`recorders` crate](crates/recorders/README.md).

> On macOS, iOS, Linux, and Android, the drivers worked with one Plaud Note Pro ([results](docs/plaud/verification-results.md)) and one SecondBrain Note ([results](docs/genspark/verification-results.md)). Windows has not been tried with a real recorder yet. Keep a copy of important recordings until you have tried it with yours.

## Recorders

| Recorder | Crate | Documents |
| --- | --- | --- |
| Plaud Note Pro | [`recorders-plaud`](crates/recorders-plaud) | [account](docs/plaud/account.md), [protocol](docs/plaud/protocol.md), [recordings](docs/plaud/recordings.md), [what was verified](docs/plaud/verification-results.md) |
| Genspark SecondBrain Note | [`recorders-genspark`](crates/recorders-genspark) | [protocol](docs/genspark/protocol.md), [recordings](docs/genspark/recordings.md), [what was verified](docs/genspark/verification-results.md) |

You need your own credentials for both. This project contains none. See [recorder maintenance](docs/maintenance.md) for supported operations and their requirements.

## What is here

| Folder | Contents |
| --- | --- |
| `crates/recorders` | The crate that applications use |
| `crates/recorders-core` | The common API, and the contract for drivers and platforms |
| `crates/recorders-desktop` | Bluetooth and Wi-Fi for [macOS, Linux, and Windows](docs/desktop.md) |
| `examples` | Android and Apple applications: how to [build and use the bindings](examples/README.md) |
| `testing` | Simulated recorders, emulated boards that run the recorders' own firmware ([Plaud](docs/plaud/firmware.md), [Genspark](docs/genspark/firmware.md)), and a proof that other UniFFI crates can share the application's library |

[Contributing](CONTRIBUTING.md) explains the checks and the release.

## License

[MIT](LICENSE). This project is not affiliated with Plaud or Genspark.
