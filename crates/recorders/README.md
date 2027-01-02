# recorders

Connect to AI voice recorders from Rust, Swift, and Kotlin: find a recorder, control a recording, copy recordings with verification, and delete them.

| Feature | Recorder | Transfers |
| --- | --- | --- |
| `plaud` | Plaud Note Pro | Bluetooth, and the recorder's Wi-Fi for large files |
| `genspark` | Genspark SecondBrain Note | Bluetooth, and the recorder's Wi-Fi for large files |

No feature is on by default. Two more features are `desktop`, for [Bluetooth and Wi-Fi on a computer](#bluetooth-and-wi-fi), and `uniffi`, for [Swift and Kotlin](#swift-and-kotlin).

```sh
cargo add recorders --features plaud,genspark
```

```rust,no_run
use std::{sync::Arc, time::Duration};

use recorders::{
    Bluetooth, Hotspot, IfUnregistered, RecorderClient, Result,
    genspark::{GensparkCredentials, genspark_driver},
    plaud::{plaud_driver, plaud_restore_account},
};

async fn copy_newest(
    bluetooth: Arc<dyn Bluetooth>,
    hotspot: Arc<dyn Hotspot>,
    plaud_account: Vec<u8>,
    genspark: Arc<GensparkCredentials>,
    folder: String,
) -> Result<()> {
    let drivers = vec![
        plaud_driver(plaud_restore_account(plaud_account)?),
        genspark_driver(genspark)?,
    ];
    let client = RecorderClient::new(bluetooth, Some(hotspot), drivers);

    for found in client.discover(Duration::from_secs(10)).await? {
        let recorder = client.connect(found, IfUnregistered::Fail).await?;
        if let Some(newest) = recorder.recordings().await?.into_iter().next() {
            // The file is complete and checked when this returns.
            let download = recorder.download(newest, folder.clone()).await?;
            println!("{}", download.copy().path());
        }
        recorder.disconnect().await;
    }
    Ok(())
}
```

The API is async and needs no particular runtime.

## Bluetooth and Wi-Fi

`Bluetooth`, `Peripheral`, and `Hotspot` are traits, because each platform has its own API.

- **macOS, Linux, Windows:** the `desktop` feature implements them. Pass `desktop::desktop_bluetooth()` and `desktop::desktop_hotspot()`, and read the [setup guide](https://github.com/hyperlapse122/recorders/blob/main/docs/desktop.md) first.
- **iOS and Android:** implement them in Swift and Kotlin. The [examples](https://github.com/hyperlapse122/recorders/tree/main/examples) contain both implementations.

### Choose for each transfer

Existing clients keep the driver's choice: every recording from a Plaud Note Pro, and large files from a SecondBrain Note. To choose at transfer time,
call `with_transport_selector` on the client and connect with the returned
client. You can pass `None` for the constructor's hotspot. The selector supplies
the Wi-Fi implementation itself, so its adapter handle and other state stay
with that transfer through `join` and `leave`.

```rust
use recorders::{async_trait, Hotspot, PlatformError, RecorderClient, Recording, WifiTransport, TransportSelector};
use std::sync::Arc;

struct Adapter {
    enabled: bool,
    connected: bool,
    hotspot: Arc<dyn Hotspot>,
}

struct Policy {
    probe: fn() -> Result<Vec<Adapter>, PlatformError>,
}

#[async_trait]
impl TransportSelector for Policy {
    async fn select(&self, _: Recording, _: u64, wifi_available: bool)
        -> Result<Option<Arc<WifiTransport>>, PlatformError>
    {
        if !wifi_available {
            return Ok(None);
        }
        Ok((self.probe)()?.into_iter()
            .find(|adapter| adapter.enabled && !adapter.connected)
            .map(|adapter| WifiTransport::new(adapter.hotspot)))
    }
}

fn configure(client: &RecorderClient, policy: Policy) -> Arc<RecorderClient> {
    client.with_transport_selector(Arc::new(policy))
}
```

The callback receives the recording, remaining source bytes and Wi-Fi availability.
Return `None` for Bluetooth. Returning `Some(WifiTransport::new(hotspot))` requests Wi-Fi even for small
files. Unsupported Wi-Fi returns `Unsupported`. Another connection can claim
the network after the probe. Selection can then return `Busy`.
Return promptly and do not await another command on the same recorder inside
the callback. The worker drops the probe after 30 seconds.
A failed or cancelled probe stops the download before transfer. Once Wi-Fi
starts, the drivers can still recover over Bluetooth without probing again.
Retrying a download probes again only if bytes are missing.

## Several recordings

`download_all` copies several recordings in one call. A Plaud recorder sends
them over one Wi-Fi connection, so the computer or phone joins its network
once. A Genspark recorder still sends them one by one, each with its own
connection when it uses Wi-Fi. Each recording has its own outcome, and one failure does not stop the
others.

```rust,no_run
# use recorders::{Recorder, Result};
# async fn copy_all(recorder: &Recorder, folder: String) -> Result<()> {
let recordings = recorder.recordings().await?;
for outcome in recorder.download_all(recordings, folder).await? {
    match outcome.download() {
        Ok(download) => println!("{}", download.copy().path()),
        Err(error) => eprintln!("{}: {error}", outcome.recording().id),
    }
}
# Ok(())
# }
```

The call itself fails when you cancel it or when the connection ends. Call it
again with the same folder: it continues and does not transfer a finished
recording again.

## Sync and remove the original

For a sync, we recommend deleting the original after you verify that the
destination has durably saved the checked copy. A download alone never deletes.
If the destination is a separate store, wait for its confirmation too.

```rust,no_run
# use recorders::{Recorder, Recording, Result};
# async fn sync(recorder: &Recorder, recording: Recording, folder: String,
#     confirm_saved: impl FnOnce(&str) -> Result<()>) -> Result<()> {
let download = recorder.download(recording, folder).await?;
let copy = download.copy();
confirm_saved(&copy.path())?;
if let Err(error) = recorder.delete(copy).await {
    eprintln!("Copy saved. Could not confirm deletion: {error}");
    return Err(error);
}
# Ok(())
# }
```

Keep the original on cancellation, partial transfer or storage failure.
If deletion is unconfirmed, check the listing before retrying. The API
confirms removal from the listing and provides no restore or trash operation.

## Swift and Kotlin

The `uniffi` feature exports the whole API, so you write no wrapper. Your application needs one Rust library of its own. It can contain other UniFFI crates too.

```toml
[lib]
crate-type = ["cdylib", "staticlib"]

[dependencies]
recorders = { version = "0.1", features = ["plaud", "genspark", "uniffi"] }
uniffi = "0.33"
```

```rust,ignore
uniffi::setup_scaffolding!();
recorders::export_bindings!();
```

Generate all bindings from that library with `uniffi-bindgen`. Build only one such library per application. Two would each contain their own copy of the types.

Swift names start with `Recorders`, such as `RecordersRecorderClient`. Kotlin uses the Rust names.

## Credentials

A recorder answers only its owner's application. Each driver takes the credentials that its recorder needs, and this project contains none. See [`recorders-plaud`](https://crates.io/crates/recorders-plaud) and [`recorders-genspark`](https://crates.io/crates/recorders-genspark).

This project is not affiliated with Plaud or Genspark.
