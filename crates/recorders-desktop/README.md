# recorders-desktop

Bluetooth and Wi-Fi for the [`recorders`](https://crates.io/crates/recorders) crates on macOS, Linux, and Windows. It works with every driver. The crate runs its own background threads, so your application needs no async runtime.

```rust,no_run
use std::{sync::Arc, time::Duration};

use recorders_core::{Driver, RecorderClient, RecorderError};
use recorders_desktop::{
    desktop_bluetooth, desktop_hotspot, desktop_recover_network, desktop_request_bluetooth,
};

async fn list(drivers: Vec<Arc<Driver>>) -> Result<(), RecorderError> {
    // An earlier process may have ended on a recorder's network.
    if let Err(error) = desktop_recover_network().await {
        eprintln!("The earlier Wi-Fi network is not back: {error}");
    }
    desktop_request_bluetooth().await?;
    let client = RecorderClient::new(desktop_bluetooth(), Some(desktop_hotspot()), drivers);
    for recorder in client.discover(Duration::from_secs(5)).await? {
        println!("{recorder:?}");
    }
    Ok(())
}
```

Pass `None` instead of `desktop_hotspot()` to keep every transfer on Bluetooth and never switch the Wi-Fi network.

macOS needs a signed app bundle with usage descriptions, and Linux needs BlueZ and NetworkManager. Read [the setup guide](https://github.com/hyperlapse122/recorders/blob/main/docs/desktop.md) before you ship.

On other systems the crate is empty, so a mobile application can depend on it. Put `recorders_desktop::uniffi_reexport_scaffolding!()` and calls of the functions behind `cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))`.

Windows has not been tested with a real recorder.
