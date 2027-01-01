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

## Deleting after a download

For sync, we recommend deleting each original once the checked copy is
durably saved at its destination. Downloads never delete automatically.
Genspark transfers plain audio, and users report that Plaud shows a warning
while recordings remain outside the trash. The device tests did not verify
that indicator or whether Genspark encrypts storage internally.
Keep a separate backup for important recordings.
The local download is an audio file, so protect it as you would any other
sensitive recording.

Pass `download.copy()` to `recorder.delete`. The library checks the recording's
listing and the local file again before sending the command, then checks the
listing for its absence. If the file is missing or changed, download it again.
If deletion returns `UnknownOutcome` or emits `DeleteUnconfirmed`, reconnect
and check the recorder's listing before deciding what to do next. A failed
or interrupted download is not a reason to delete the original.

The device tests confirmed that a deleted recording disappeared from the
listing. They did not establish whether either recorder has a recoverable trash.
Treat deletion as permanent. See the device results linked above for the scope
of the tests.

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
