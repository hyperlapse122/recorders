# Use recorders on a desktop

The `recorders-desktop` crate gives a `RecorderClient` the Bluetooth and Wi-Fi of macOS, Linux, or Windows. This guide lists what each system needs and explains what happens to the Wi-Fi connection. What was measured with a real recorder is in [desktop verification](desktop-verification.md).

## Requirements

| System | To build | To run |
| --- | --- | --- |
| macOS | Rust, and Xcode or the Command Line Tools | The Bluetooth permission. Wi-Fi also needs the Location permission. |
| Linux | Rust and a C linker. The D-Bus library is not needed. | BlueZ with an LE adapter that is on. Wi-Fi needs NetworkManager with `AddAndActivateConnection2` (1.16 or newer), which must manage the adapter. |
| Windows | Rust with the MSVC target, the Visual Studio C++ Build Tools, and a Windows SDK | Windows 10 or 11 with Bluetooth LE. Wi-Fi needs the WLAN AutoConfig service. Windows 11 24H2 also needs location access for desktop apps. |

A Plaud Note Pro connects to TCP port 8081 of the computer during a Wi-Fi transfer. Let that port through a firewall for the recorder's network. Otherwise the transfer continues over Bluetooth after about 15 seconds.

On Linux, use the desktop session of the user who owns the Wi-Fi connection. Nothing needs root. Windows describes its location setting in [Wi-Fi access and location](https://learn.microsoft.com/en-us/windows/win32/nativewifi/wi-fi-access-location-changes).

A Swift application on macOS that links the Rust code as a static library must also link CoreBluetooth, CoreLocation, CoreWLAN, and SecurityFoundation.

## Permissions on macOS

Call `desktop_request_bluetooth` before the first scan. It waits up to 60 seconds for the user's answer. `discover` gives up 10 seconds after the requested duration, so a scan that opens the prompt itself usually fails.

Call `desktop_request_location` before the first Wi-Fi transfer. Without the Location permission, macOS hides the names of networks, and the crate then refuses to switch.

Ship an app bundle with these keys in its `Info.plist`:

```xml
<key>NSBluetoothAlwaysUsageDescription</key>
<string>Bluetooth connects this Mac to your recorder.</string>
<key>NSLocationUsageDescription</key>
<string>macOS needs your location permission to name Wi-Fi networks. The app uses it to join your recorder and leave it again.</string>
<key>NSLocationWhenInUseUsageDescription</key>
<string>macOS needs your location permission to name Wi-Fi networks. The app uses it to join your recorder and leave it again.</string>
```

Sign the bundle and start it from Finder or with `open`. macOS hides Wi-Fi names from a program that a terminal started, even when the bundle has the permission. During development, an ad-hoc signature is enough:

```sh
codesign --force --sign - "My App.app"
open -W --stdout app.log --stderr app.log "My App.app"
```

Bluetooth also works from a terminal. macOS then asks for the permission of the terminal.

## How Wi-Fi switching works

A driver that supports fast transfers asks the crate to join the network of the recorder, and to leave it afterwards.

1. The crate prefers a Wi-Fi adapter that is not connected. Otherwise it takes over a connected one. It refuses when the system does not say which network that adapter uses.
2. It writes a recovery record before it changes anything. The record contains the adapter, the recorder's network name, the earlier network, and the temporary profile. It never contains the password.
3. It joins. macOS can take up to 45 seconds, because the recorder's network appears some seconds after the request and macOS cannot interrupt a scan.
4. It leaves, returns to the earlier network, and removes the record. A network that the user chose in the meantime stays.

If returning fails, the record stays. The core reports `NetworkNotRestored`, and `desktop_recover_network` tries again. Call that function when your application starts too, because a process can end at any moment. It fails while a process is on a recorder's network, and it does nothing without a record.

Only one process of a user can switch at a time. A second recorder that wants Wi-Fi gets an error and can use Bluetooth.

| System | Folder of the record | Way back |
| --- | --- | --- |
| Linux | `$XDG_STATE_HOME/recorders`, or `~/.local/state/recorders` | NetworkManager ends the recorder's connection when the process ends. The crate deletes the temporary profile by its UUID and activates the earlier one. The recorder's network never becomes the default route. |
| Windows | `%LOCALAPPDATA%\recorders` | The crate deletes its temporary user profile and connects the earlier one. |
| macOS | `~/Library/Application Support/recorders` | The crate leaves the recorder's network, and macOS chooses the next one. If auto-join is off for the earlier network, the user must select it again. The crate removes the saved entry of the recorder's network unless the user had saved it before. macOS can ask for an administrator then. |

A record that cannot be read is an error, and the crate keeps it. Check which network the computer uses, then delete the file.

## Check a change

These commands use no radio and change no network:

```sh
cargo test -p recorders-desktop
cargo clippy -p recorders-desktop --all-targets --features _testing,uniffi -- -D warnings
skills/wifi-recovery/scripts/check.py
```

Repeat the procedures in [desktop verification](desktop-verification.md) with a recorder after a change to the calls into BlueZ, NetworkManager, CoreBluetooth, CoreWLAN, or WLAN.
