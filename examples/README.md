# Examples

Two small applications that connect to a recorder, copy a recording, and delete
the original. They show how to build the bindings and how to use them.

| Folder | Contents |
| --- | --- |
| `bindings` | The Rust crate that the application owns. Both applications use it. |
| `android` | Kotlin and Jetpack Compose |
| `apple` | Swift and SwiftUI, for iOS and macOS |

An application contains exactly one Rust library, and all its bindings are
generated from that library. Two libraries would each have their own copy of the
core, and could not share objects.

## Build

You need Rust 1.101 or later.

### Android

You need JDK 21, the Android SDK with platform 37, and NDK 29.0.14206865. Set
`ANDROID_HOME`.

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cd examples/android
./gradlew assembleDebug        # builds Rust, generates the Kotlin code, builds the APK
./gradlew testDebugUnitTest
```

### Apple

You need a Mac with Apple silicon and Xcode 27.

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin
cd examples/apple
./build-bindings.sh            # builds Rust, generates the Swift code and an XCFramework
xcodebuild -project Example.xcodeproj -scheme Example \
  -destination 'generic/platform=iOS Simulator' build
(cd RecorderKit && xcrun swift test)
```

Run `build-bindings.sh` again after each change in Rust. For a real iPhone, open
`Example.xcodeproj` and choose your team. The team needs the Hotspot
Configuration capability, which free teams do not have.

### Without a recorder

These builds replace Bluetooth and Wi-Fi with a recorder that exists only in
memory. The normal builds do not contain it.

```sh
./gradlew installDebug -Psimulated          # in examples/android

./build-bindings.sh --simulated             # in examples/apple
xcodebuild -project Example.xcodeproj -scheme Example \
  -destination 'platform=iOS Simulator,name=iPhone 17' \
  SWIFT_ACTIVE_COMPILATION_CONDITIONS='DEBUG SIMULATED' build
```

## Use it in your application

1. Copy `bindings`. In `Cargo.toml`, use `recorders` from crates.io with the
   feature `uniffi` and one feature per recorder, and remove the two toy crates.
   In `src/lib.rs`, keep `recorders::export_bindings!()`. If you have another
   Rust library with UniFFI, add its dependency, and one line
   `my_library::uniffi_reexport_scaffolding!()`.
2. Copy the build step: the `BuildBindings` task and the two dependencies below
   its comment in `android/app/build.gradle.kts`, or `apple/build-bindings.sh`
   and `apple/RecorderKit/Package.swift`.
3. Copy the platform code: `android/.../platform`, or `BluetoothActor.swift`,
   `CoreBluetoothRadio.swift`, `CoreBluetoothPeripheral.swift` and
   `WiFiHotspot.swift`. It does not depend on the recorder's model. Create each
   object once per process.
4. Write your own `Drivers.kt` or `Drivers.swift`. This is the only file that
   names a recorder's driver. The examples start with a toy driver, which finds
   no real recorder. The second function in the file creates the real drivers
   from your user's credentials. Get them from your server or from the user,
   and keep them in the Keychain or encrypted with an Android Keystore key.
   Never put them into the repository or the application package.
5. Declare what the system asks for:

   | | Android | Apple |
   | --- | --- | --- |
   | Bluetooth | the permissions in `AndroidManifest.xml`; ask for those in `Platform.device.kt` before a scan | `NSBluetoothAlwaysUsageDescription` |
   | Wi-Fi | the same | `NSLocalNetworkUsageDescription`, and the entitlement in `Hotspot.entitlements` |
   | Release build | `proguard-rules.pro`, or the generated code fails at run time | |

   An Android application with a `targetSdk` of 37 or higher must also declare
   and request
   [`ACCESS_LOCAL_NETWORK`](https://developer.android.com/privacy-and-security/local-network-permission).
   The example targets 36, where Android grants it.

   Pass no `Hotspot` to `RecorderClient` to copy only over Bluetooth. Then you
   need nothing for Wi-Fi.

## Keep in mind

- UniFFI cancels Rust with a Kotlin coroutine, but not with a Swift task. In
  Swift, wrap a call that the user can cancel in `cancellable`, as
  `RecorderModel.swift` does for a download.
- Read `nextEvent` in one place, until it fails with `Disconnected`.
- Delete only with the `copy` of a finished download. The core checks the file
  again before it deletes the original.
- `IfUnregistered.FAIL` refuses a new recorder. `REGISTER` makes your user its
  owner, so ask first.
- iOS asks the user before it joins the recorder's network, and Android asks
  the first time. Start a download only from a visible screen.
- `WiFiHotspot` does not join the recorder's network when it detects that
  Personal Hotspot is on, and the download continues over Bluetooth. Treat this
  as a fallback only: it looks for the address of a network bridge, which was not
  measured on an iPhone and can be missing while no device is connected. Also let
  the user turn Wi-Fi transfers off. Then pass no `Hotspot`, or return `nil` from
  a `TransportSelector`.
- The examples stay in the foreground. A download in the background needs a
  foreground service on Android, and the `bluetooth-central` background mode on iOS.
