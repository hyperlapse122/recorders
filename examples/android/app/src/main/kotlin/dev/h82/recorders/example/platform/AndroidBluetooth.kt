package dev.h82.recorders.example.platform

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.location.LocationManager
import android.os.Build
import java.time.Duration
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.recorders_core.Advertisement
import uniffi.recorders_core.Bluetooth
import uniffi.recorders_core.ManufacturerData
import uniffi.recorders_core.Peripheral
import uniffi.recorders_core.PlatformException

/** Finds Bluetooth LE peripherals with Android's scanner. */
@SuppressLint("MissingPermission")
class AndroidBluetooth(context: Context) : Bluetooth {
    private val context = context.applicationContext
    private val adapter: BluetoothAdapter?
        get() = context.getSystemService(BluetoothManager::class.java)?.adapter

    /**
     * Ignores `services`, because a scan needs no filter while the application
     * is visible. Android pauses a scan without one when the screen is off.
     */
    override suspend fun scan(services: List<String>, duration: Duration): List<Advertisement> =
        context.withPermissions(bluetoothPermissions) {
            requireLocation()
            val scanner = enabled().bluetoothLeScanner ?: throw PlatformException.Failed("Bluetooth is off")
            val found = ConcurrentHashMap<String, Advertisement>()
            val failure = CompletableDeferred<Nothing>()
            val callback = object : ScanCallback() {
                override fun onScanResult(callbackType: Int, result: ScanResult) {
                    found[result.device.address] = advertisement(result)
                }

                // Error 6 means more than five scans within 30 seconds.
                override fun onScanFailed(errorCode: Int) {
                    failure.completeExceptionally(PlatformException.Failed("the scan failed ($errorCode)"))
                }
            }
            val settings = ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build()
            try {
                scanner.startScan(null, settings, callback)
                withTimeoutOrNull(duration.toMillis()) { failure.await() }
            } finally {
                // Also when the core cancels the coroutine.
                ignoringErrors { scanner.stopScan(callback) }
            }
            // Android does not report that switching Bluetooth off ended the scan.
            enabled()
            found.values.toList()
        }

    override fun peripheral(peripheral: String): Peripheral {
        if (!BluetoothAdapter.checkBluetoothAddress(peripheral)) {
            throw PlatformException.Failed("not a Bluetooth address: $peripheral")
        }
        return AndroidPeripheral(context, enabled().getRemoteDevice(peripheral))
    }

    private fun enabled() = adapter?.takeIf { it.isEnabled } ?: throw PlatformException.Failed("Bluetooth is off")

    /** Android 11 and older find nothing while the location is off, without an error. */
    private fun requireLocation() {
        if (Build.VERSION.SDK_INT > 30) return
        if (context.getSystemService(LocationManager::class.java)?.isLocationEnabled == false) {
            throw PlatformException.Failed("the location is off")
        }
    }

    private fun advertisement(result: ScanResult): Advertisement {
        val sections = result.scanRecord?.manufacturerSpecificData
        return Advertisement(
            peripheral = result.device.address,
            name = result.scanRecord?.deviceName,
            // Android already took the company identifier off the data.
            manufacturerData = (0 until (sections?.size() ?: 0)).map {
                ManufacturerData(sections!!.keyAt(it).toUShort(), sections.valueAt(it))
            },
            rssi = result.rssi.toShort(),
        )
    }
}
