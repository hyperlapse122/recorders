package dev.h82.recorders.example

import android.content.Context
import dev.h82.recorders.example.platform.AndroidBluetooth
import dev.h82.recorders.example.platform.AndroidHotspot
import dev.h82.recorders.example.platform.bluetoothPermissions
import dev.h82.recorders.example.platform.hotspotPermissions

fun platform(context: Context) = Platform(
    bluetooth = AndroidBluetooth(context),
    hotspot = AndroidHotspot(context),
    permissions = (bluetoothPermissions + hotspotPermissions).distinct(),
)
