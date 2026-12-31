package dev.h82.recorders.example

import uniffi.recorders_core.Bluetooth
import uniffi.recorders_core.Hotspot

/** What `platform(context)` in `src/device` or `src/simulated` returns. */
class Platform(
    val bluetooth: Bluetooth,
    /** `null` transfers everything over Bluetooth. */
    val hotspot: Hotspot?,
    val permissions: List<String>,
)
