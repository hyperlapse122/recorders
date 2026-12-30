package dev.h82.recorders.example.platform

import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.bluetooth.le.BluetoothLeScanner
import android.content.Context
import android.content.pm.PackageManager
import android.location.LocationManager
import android.net.ConnectivityManager
import org.junit.Assert.assertTrue
import org.mockito.ArgumentMatchers.anyString
import org.mockito.Mockito.mock
import org.mockito.Mockito.`when`

const val ADDRESS = "00:11:22:33:44:55"

/** The Android services that the platform code uses. Everything is granted and on. */
class FakePhone {
    val context: Context = mock(Context::class.java)
    val adapter: BluetoothAdapter = mock(BluetoothAdapter::class.java)
    val scanner: BluetoothLeScanner = mock(BluetoothLeScanner::class.java)
    val device: BluetoothDevice = mock(BluetoothDevice::class.java)
    val location: LocationManager = mock(LocationManager::class.java)
    val connectivity: ConnectivityManager = mock(ConnectivityManager::class.java)

    init {
        val manager = mock(BluetoothManager::class.java)
        `when`(context.applicationContext).thenReturn(context)
        `when`(context.getSystemService(BluetoothManager::class.java)).thenReturn(manager)
        `when`(context.getSystemService(LocationManager::class.java)).thenReturn(location)
        `when`(context.getSystemService(ConnectivityManager::class.java)).thenReturn(connectivity)
        `when`(context.checkSelfPermission(anyString())).thenReturn(PackageManager.PERMISSION_GRANTED)
        `when`(manager.adapter).thenReturn(adapter)
        `when`(location.isLocationEnabled).thenReturn(true)
        `when`(adapter.bluetoothLeScanner).thenReturn(scanner)
        `when`(adapter.isEnabled).thenReturn(true)
        `when`(device.address).thenReturn(ADDRESS)
    }

    fun deny(permission: String) {
        `when`(context.checkSelfPermission(permission)).thenReturn(PackageManager.PERMISSION_DENIED)
    }
}

/** Runs `action` and returns the error of type `E` that it must throw. */
suspend inline fun <reified E : Throwable> failure(crossinline action: suspend () -> Unit): E {
    val error = runCatching { action() }.exceptionOrNull()
    assertTrue("expected ${E::class.simpleName}, got $error", error is E)
    return error as E
}
