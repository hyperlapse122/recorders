# recorders-genspark

The driver for the Genspark SecondBrain Note voice recorder. It works with
[`recorders-core`](https://crates.io/crates/recorders-core), which needs an
implementation of its `Bluetooth` trait for your platform.

```rust
use std::{sync::Arc, time::Duration};

use recorders_core::{Bluetooth, Hotspot, IfUnregistered, RecorderClient, Result};
use recorders_genspark::{GensparkCredentials, genspark_driver};

async fn copy_everything(
    bluetooth: Arc<dyn Bluetooth>,
    hotspot: Option<Arc<dyn Hotspot>>,
    credentials: Arc<GensparkCredentials>,
    directory: &str,
) -> Result<()> {
    let client = RecorderClient::new(bluetooth, hotspot, vec![genspark_driver(credentials)?]);
    for found in client.discover(Duration::from_secs(15)).await? {
        let recorder = client.connect(found, IfUnregistered::Fail).await?;
        for recording in recorder.recordings().await? {
            let download = recorder.download(recording, directory.into()).await?;
            println!("{}", download.copy().path());
        }
        recorder.disconnect().await;
    }
    Ok(())
}
```

- **Keys.** The recorder only answers an application that has the
  manufacturer's app key and AES key. This crate does not contain them. Pass your
  own copy to `GensparkCredentials::new`.
- **Owner id.** The recorder does not store who owns it. The id is only a name
  for your application, which `GensparkRecorder::owner_id` returns. Use one
  directory for each owner.
- **Files.** A download is an Ogg Opus file that common players open.
- **Wi-Fi.** With a `Hotspot`, a download of 750,000 bytes or more uses the
  recorder's own access point and interrupts the network of the computer or
  phone. A smaller one is faster over Bluetooth.
- **More features.** `genspark_recorder` gives access to live audio, the
  quality setting, formatting, unbinding, and the factory reset.

The feature `uniffi` exports the API to Swift and Kotlin. The
[protocol](https://github.com/hyperlapse122/recorders/blob/main/docs/genspark/protocol.md)
and what was measured with a real recorder are documented in the repository.

This is not a product of the manufacturer.

License: MIT
