package dev.h82.recorders.example.platform

import android.Manifest
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanRecord
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.util.SparseArray
import java.time.Duration
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.mockito.ArgumentCaptor
import org.mockito.ArgumentMatchers.any
import org.mockito.ArgumentMatchers.isNull
import org.mockito.Mockito.mock
import org.mockito.Mockito.verify
import org.mockito.Mockito.verifyNoInteractions
import org.mockito.Mockito.`when`
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.recorders_core.PlatformException

private val SCAN_TIME = Duration.ofSeconds(8)

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
@OptIn(ExperimentalCoroutinesApi::class)
class AndroidBluetoothTest {
    private val phone = FakePhone()
    private val bluetooth = AndroidBluetooth(phone.context)

    @Test
    fun returnsEachPeripheralOnceWithItsLatestAdvertisement() = runTest {
        val scan = async { bluetooth.scan(emptyList(), SCAN_TIME) }
        val callback = startedScan()
        callback.onScanResult(ScanSettings.CALLBACK_TYPE_ALL_MATCHES, result("A", -70))
        callback.onScanResult(ScanSettings.CALLBACK_TYPE_ALL_MATCHES, result("B", -60))
        callback.onScanResult(ScanSettings.CALLBACK_TYPE_ALL_MATCHES, result("A", -50))

        val found = scan.await().associateBy { it.peripheral }
        assertEquals(setOf("A", "B"), found.keys)
        val latest = found.getValue("A")
        assertEquals((-50).toShort(), latest.rssi)
        assertEquals("Recorder", latest.name)
        assertEquals(0xfffeu.toUShort(), latest.manufacturerData.single().company)
        assertArrayEquals(byteArrayOf(1, 2), latest.manufacturerData.single().data)
        assertEquals(SCAN_TIME.toMillis(), currentTime)
        verify(phone.scanner).stopScan(callback)
    }

    @Test
    fun stopsTheScanWhenItIsCancelled() = runTest {
        val scan = launch { bluetooth.scan(emptyList(), SCAN_TIME) }
        val callback = startedScan()
        scan.cancelAndJoin()
        verify(phone.scanner).stopScan(callback)
    }

    @Test
    fun reportsAFailedScanAtOnceAndStopsIt() = runTest {
        val scan = async { failure<PlatformException.Failed> { bluetooth.scan(emptyList(), SCAN_TIME) } }
        val callback = startedScan()
        callback.onScanFailed(6)
        assertEquals("the scan failed (6)", scan.await().reason)
        assertEquals(0L, currentTime)
        verify(phone.scanner).stopScan(callback)
    }

    @Test
    fun reportsThatBluetoothWasSwitchedOffDuringTheScan() = runTest {
        val scan = async { failure<PlatformException.Failed> { bluetooth.scan(emptyList(), SCAN_TIME) } }
        startedScan()
        `when`(phone.adapter.isEnabled).thenReturn(false)
        assertEquals("Bluetooth is off", scan.await().reason)
    }

    @Test
    fun doesNotScanWhileBluetoothIsOff() = runTest {
        `when`(phone.adapter.isEnabled).thenReturn(false)
        failure<PlatformException.Failed> { bluetooth.scan(emptyList(), SCAN_TIME) }
        verifyNoInteractions(phone.scanner)
    }

    @Test
    fun needsOnlyTheBluetoothPermissionsSinceAndroid12() = runTest {
        phone.deny(Manifest.permission.ACCESS_FINE_LOCATION)
        `when`(phone.location.isLocationEnabled).thenReturn(false)
        bluetooth.scan(emptyList(), SCAN_TIME)

        for (permission in listOf(Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.BLUETOOTH_CONNECT)) {
            val phone = FakePhone().apply { deny(permission) }
            failure<PlatformException.PermissionDenied> {
                AndroidBluetooth(phone.context).scan(emptyList(), SCAN_TIME)
            }
            verifyNoInteractions(phone.scanner)
        }
    }

    @Test
    @Config(sdk = [30])
    fun needsTheLocationBeforeAndroid12() = runTest {
        phone.deny(Manifest.permission.BLUETOOTH_SCAN)
        bluetooth.scan(emptyList(), SCAN_TIME)

        `when`(phone.location.isLocationEnabled).thenReturn(false)
        failure<PlatformException.Failed> { bluetooth.scan(emptyList(), SCAN_TIME) }
        phone.deny(Manifest.permission.ACCESS_FINE_LOCATION)
        failure<PlatformException.PermissionDenied> { bluetooth.scan(emptyList(), SCAN_TIME) }
    }

    @Test
    fun reportsASecurityExceptionAsARefusal() = runTest {
        `when`(phone.scanner.startScan(isNull(), any(), any<ScanCallback>())).thenThrow(SecurityException("no"))
        failure<PlatformException.PermissionDenied> { bluetooth.scan(emptyList(), SCAN_TIME) }
    }

    private fun TestScope.startedScan(): ScanCallback {
        runCurrent()
        val callbacks = ArgumentCaptor.forClass(ScanCallback::class.java)
        verify(phone.scanner).startScan(isNull(), any(), callbacks.capture())
        return callbacks.value
    }

    private fun result(address: String, rssi: Int): ScanResult {
        val device = mock(android.bluetooth.BluetoothDevice::class.java)
        `when`(device.address).thenReturn(address)
        val record = mock(ScanRecord::class.java)
        `when`(record.deviceName).thenReturn("Recorder")
        val sections = SparseArray<ByteArray>().apply { put(0xfffe, byteArrayOf(1, 2)) }
        `when`(record.manufacturerSpecificData).thenReturn(sections)
        val result = mock(ScanResult::class.java)
        `when`(result.device).thenReturn(device)
        `when`(result.scanRecord).thenReturn(record)
        `when`(result.rssi).thenReturn(rssi)
        return result
    }
}
