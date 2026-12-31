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
