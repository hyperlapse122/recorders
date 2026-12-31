package dev.h82.recorders.example.platform

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import uniffi.recorders_core.PlatformException

/** The permissions to ask for before a scan or a connection. */
val bluetoothPermissions: List<String>
    get() = if (Build.VERSION.SDK_INT >= 31) {
        listOf(Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.BLUETOOTH_CONNECT)
    } else {
        location
    }

/**
 * The permissions to ask for before a download over Wi-Fi. On Android 13 and
 * later the user sees them as the same permission as Bluetooth.
 */
val hotspotPermissions: List<String>
    get() = if (Build.VERSION.SDK_INT >= 33) listOf(Manifest.permission.NEARBY_WIFI_DEVICES) else location

/** Android ignores a request for the precise location alone. */
private val location = listOf(Manifest.permission.ACCESS_COARSE_LOCATION, Manifest.permission.ACCESS_FINE_LOCATION)

/** Reports every way in which Android refuses access as [PlatformException.PermissionDenied]. */
internal inline fun <T> Context.withPermissions(permissions: List<String>, action: () -> T): T {
    val missing = permissions.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
    if (missing.isNotEmpty()) {
        throw PlatformException.PermissionDenied(missing.joinToString { it.substringAfterLast('.') })
    }
    return try {
        action()
    } catch (error: SecurityException) {
        throw PlatformException.PermissionDenied(error.message ?: "the system refused access")
    }
}

/** For clean-up, which throws once Bluetooth is off or the permission is gone. */
internal inline fun ignoringErrors(action: () -> Unit) {
    try {
        action()
    } catch (_: RuntimeException) {
        // Nothing is left to clean up.
    }
}
