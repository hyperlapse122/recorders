# recorders-plaud

An unofficial driver for the Plaud Note Pro voice recorder, over Bluetooth and the recorder's own Wi-Fi. It implements the common API of [`recorders-core`](https://crates.io/crates/recorders-core): discovery, status, recording control, verified downloads, and deletions. `plaud_recorder` adds what only this recorder has: live audio, name, battery mode, beacon, Find My, USB disk, and the check for newer firmware.

```rust,no_run
use std::{sync::Arc, time::Duration};

use recorders_core::{Bluetooth, IfUnregistered, RecorderClient, Result};
use recorders_plaud::{plaud_driver, plaud_restore_account};

/// `saved` comes from `PlaudAccount::save` after `plaud_sign_in`.
async fn copy_newest(bluetooth: Arc<dyn Bluetooth>, saved: Vec<u8>, folder: String) -> Result<()> {
    let account = plaud_restore_account(saved)?;
    let client = RecorderClient::new(bluetooth, None, vec![plaud_driver(account)]);
    for found in client.discover(Duration::from_secs(10)).await? {
        let recorder = client.connect(found, IfUnregistered::Fail).await?;
        if let Some(newest) = recorder.recordings().await?.into_iter().next() {
            // A complete, checked Ogg Opus file.
            let download = recorder.download(newest, folder.clone()).await?;
            println!("{}", download.copy().path());
        }
        recorder.disconnect().await;
    }
    Ok(())
}
```

## Account

A Note Pro answers only its owner, and encrypts recordings for the owner's key. `plaud_sign_in` gets both from Plaud's account service. Use it with accounts and recorders that you own or may manage.

- The application supplies the response key that opens the encrypted replies of the service. This crate contains none.
- `PlaudAccount::save` returns the private key and the access token. Keep the bytes in Keychain or in a file that a Keystore key encrypts.
- Save again after the first connection to a recorder. It then connects without a network.
- `IfUnregistered::Register` makes the account the owner of a new recorder. Ask the user first.

## Wi-Fi

By default, a client with a `Hotspot` transfers every recording over the recorder's access point and interrupts the network of the computer or phone. A recording of 42 minutes then took 23 to 32 seconds instead of 147 on a computer. When Wi-Fi fails, the download continues over Bluetooth.

Joining the network and leaving it again takes about 25 seconds. `Recorder::download_all` does that once for all its recordings, and each `Recorder::download` does it again. Bluetooth copied a single recording of 13 KB in 0.4 seconds.

The recorder connects to TCP port 8081 of the computer or phone, so a firewall must let it in. When another program uses that port, the download stays on Bluetooth.

Use `RecorderClient::with_transport_selector` to choose. The driver asks once for each call, with the first recording and the missing bytes of all. Return `None` to keep a small transfer on Bluetooth.

## Deleting recordings

For sync, we recommend calling `recorder.delete(download.copy()).await` once
the checked file is durably saved. A download never deletes automatically.
Keep a separate backup for important recordings. If a download
fails, keep the original and try again. If deletion returns `UnknownOutcome`
or emits `DeleteUnconfirmed`, reconnect and check the listing before taking
further action. The device test confirmed removal from the listing, but did not
establish a recoverable trash. Treat deletion as permanent.

Users report a warning indicator for recordings outside the trash. The device
tests did not verify this indicator. The recorder encrypts its source file, but the download is a decrypted Ogg
Opus file. Protect the downloaded file as sensitive audio.

## Build

HTTPS uses rustls with `aws-lc-rs`, which contains C code, so a build needs a C compiler for the target. For Android, point `CC_<target>` and `AR_<target>` to the NDK, or build with `cargo-ndk`.

The `uniffi` feature exports the API to Swift and Kotlin. The `_testing` feature exposes the wire codecs for simulators. **Semantic versioning does not cover the `_testing` feature.**

This project is not affiliated with Plaud.
