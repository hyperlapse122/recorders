import RecorderKit

/// What the core needs from the system.
struct Platform {
  let bluetooth: any RecordersBluetooth
  /// `nil` transfers everything over Bluetooth.
  let hotspot: (any RecordersHotspot)?
}

#if !SIMULATED
  func platform() -> Platform {
    #if os(iOS)
      Platform(bluetooth: CoreBluetoothRadio(), hotspot: WiFiHotspot())
    #else
      Platform(bluetooth: CoreBluetoothRadio(), hotspot: nil)
    #endif
  }
#endif
