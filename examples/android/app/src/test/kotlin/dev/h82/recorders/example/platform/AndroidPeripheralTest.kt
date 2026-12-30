package dev.h82.recorders.example.platform

import android.Manifest
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothGattService
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothStatusCodes
import android.os.Build
import java.util.UUID
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.mockito.ArgumentMatchers.any
import org.mockito.ArgumentMatchers.anyInt
import org.mockito.ArgumentMatchers.eq
import org.mockito.Mockito.mock
import org.mockito.Mockito.never
import org.mockito.Mockito.verify
import org.mockito.Mockito.`when`
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.recorders_core.GattProfile
import uniffi.recorders_core.PlatformException
import uniffi.recorders_core.WriteKind

private fun uuid(short: String) = "0000$short-0000-1000-8000-00805f9b34fb"

private val PROFILE = GattProfile(service = uuid("fee0"), notify = uuid("fee1"), write = uuid("fee2"))
private const val OK = BluetoothGatt.GATT_SUCCESS

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
@OptIn(ExperimentalCoroutinesApi::class)
@Suppress("DEPRECATION")
class AndroidPeripheralTest {
    private val phone = FakePhone()
    private val peripheral = AndroidPeripheral(phone.context, phone.device)
    private val attempts = mutableListOf<FakeGatt>()

    @Test
    fun retriesTransientFailures() = runTest {
        for (status in listOf(62, 133, 147)) {
            attempts.clear()
            val start = currentTime
            connectWith(status, status, OK)
            peripheral.connect(PROFILE)
            assertEquals(3, attempts.size)
            assertEquals(800L, currentTime - start)
            attempts.take(2).forEach { it.verifyClosed() }
            peripheral.disconnect()
            attempts.last().verifyClosed()
        }
    }

    @Test
    fun givesUpAfterSixTransientFailures() = runTest {
        connectWith(133, 133, 133, 133, 133, 133, OK)
        val error = failure<PlatformException.Failed> { peripheral.connect(PROFILE) }
        assertEquals("Bluetooth connect failed (133)", error.reason)
        assertEquals(6, attempts.size)
        assertEquals(2_000L, currentTime)
        attempts.forEach { it.verifyClosed() }
    }

    @Test
    fun doesNotRetryOtherFailures() = runTest {
        connectWith(8, OK)
        val error = failure<PlatformException.Failed> { peripheral.connect(PROFILE) }
        assertEquals("Bluetooth connect failed (8)", error.reason)
        attempts.single().verifyClosed()
    }

    @Test
    fun failsWhenAndroidOpensNoConnection() = runTest {
        failure<PlatformException.Failed> { peripheral.connect(PROFILE) }
        assertEquals(0L, currentTime)
    }

    @Test
    fun cancellingClosesAnAttemptThatAndroidNeverAnswers() = runTest {
        connectWith(null)
        val connecting = launch { peripheral.connect(PROFILE) }
        runCurrent()
        connecting.cancelAndJoin()
        attempts.single().verifyClosed()
    }

    @Test
    fun cancellingBetweenAttemptsStopsRetrying() = runTest {
        connectWith(133, OK)
        val connecting = launch { peripheral.connect(PROFILE) }
        runCurrent()
        connecting.cancelAndJoin()
        testScheduler.advanceTimeBy(10_000)
        assertEquals(1, attempts.size)
    }

    @Test
    fun disconnectingAbandonsAnAttempt() = runTest {
        connectWith(null)
        val connecting = async { failure<PlatformException.Disconnected> { peripheral.connect(PROFILE) } }
        runCurrent()
        peripheral.disconnect()
        connecting.await()
        attempts.single().verifyClosed()
    }

    @Test
    fun disconnectingBetweenAttemptsStopsRetrying() = runTest {
        connectWith(133, OK)
        val connecting = async { failure<PlatformException.Disconnected> { peripheral.connect(PROFILE) } }
        runCurrent()
        peripheral.disconnect()
        connecting.await()
        assertEquals(1, attempts.size)
    }

    @Test
    fun waitsForTheConfirmedSubscriptionAndKeepsWhatArrivedBefore() = runTest {
        connectWith(OK) { answersSubscription = false }
        val connecting = launch { peripheral.connect(PROFILE) }
        runCurrent()
        assertFalse(connecting.isCompleted)
        val gatt = attempts.single()
        gatt.notify(byteArrayOf(1))
        gatt.callback.onDescriptorWrite(gatt.gatt, gatt.descriptor, OK)
        connecting.join()
        assertArrayEquals(byteArrayOf(1), peripheral.receive())
    }

    @Test
    @Config(sdk = [30, 34])
    fun writesReceivesAndReads() = runTest {
        connectWith(OK)
        peripheral.connect(PROFILE)
        val gatt = attempts.single()
        assertArrayEquals(BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE, gatt.subscription)
        assertEquals(244u, peripheral.maxWrite(WriteKind.WITH_RESPONSE))

        peripheral.write(byteArrayOf(1, 2), WriteKind.WITH_RESPONSE)
        peripheral.write(byteArrayOf(3), WriteKind.WITHOUT_RESPONSE)
        assertEquals(
            listOf(
                listOf<Byte>(1, 2) to BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT,
                listOf<Byte>(3) to BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE,
            ),
            gatt.written,
        )

        gatt.notify(byteArrayOf(9), gatt.writer)
        val value = byteArrayOf(4, 5)
        gatt.notify(value)
        value[0] = 0
        gatt.notify(byteArrayOf())
        gatt.notify(byteArrayOf(6))
        assertArrayEquals(byteArrayOf(4, 5), peripheral.receive())
        assertArrayEquals(byteArrayOf(6), peripheral.receive())

        assertArrayEquals(byteArrayOf(87), peripheral.read(uuid("180f"), uuid("2a19")))
        failure<PlatformException.Failed> { peripheral.read(uuid("180f"), uuid("2a20")) }
    }

    @Test
    fun rejectsAValueThatAndroidWouldCutOff() = runTest {
        connectWith(OK)
        peripheral.connect(PROFILE)
        failure<PlatformException.Failed> { peripheral.write(ByteArray(245), WriteKind.WITHOUT_RESPONSE) }
        assertTrue(attempts.single().written.isEmpty())
    }

    @Test
    fun connectsWithTheDefaultMtuWhenTheNegotiationFails() = runTest {
        connectWith(OK) { mtuStatus = 4 }
        peripheral.connect(PROFILE)
        assertEquals(20u, peripheral.maxWrite(WriteKind.WITH_RESPONSE))
    }

    @Test
    fun aLostLinkFailsThePendingCallsAfterTheQueueIsRead() = runTest {
        connectWith(OK) { answersWrites = false }
        peripheral.connect(PROFILE)
        val gatt = attempts.single()
        gatt.notify(byteArrayOf(4))
        val writing = async { failure<PlatformException.Disconnected> { peripheral.write(byteArrayOf(1), WriteKind.WITH_RESPONSE) } }
        runCurrent()
        gatt.callback.onConnectionStateChange(gatt.gatt, 8, BluetoothProfile.STATE_DISCONNECTED)
        writing.await()
        assertArrayEquals(byteArrayOf(4), peripheral.receive())
        failure<PlatformException.Disconnected> { peripheral.receive() }
        failure<PlatformException.Disconnected> { peripheral.write(byteArrayOf(1), WriteKind.WITH_RESPONSE) }
        gatt.verifyClosed()
    }

    @Test
    fun disconnectingFailsThePendingReceiveAndCanBeRepeated() = runTest {
        connectWith(OK)
        peripheral.connect(PROFILE)
        val receiving = async { failure<PlatformException.Disconnected> { peripheral.receive() } }
        runCurrent()
        peripheral.disconnect()
        peripheral.disconnect()
        receiving.await()
        attempts.single().verifyClosed()
    }

    @Test
    fun endsTheLinkInsteadOfLosingANotification() = runTest {
        connectWith(OK)
        peripheral.connect(PROFILE)
        repeat(4097) { attempts.single().notify(byteArrayOf(1)) }
        attempts.single().verifyClosed()
    }

    @Test
    fun doesNotConnectWithoutPermission() = runTest {
        phone.deny(Manifest.permission.BLUETOOTH_CONNECT)
        failure<PlatformException.PermissionDenied> { peripheral.connect(PROFILE) }
        verify(phone.device, never()).connectGatt(any(), eq(false), any(), anyInt())
    }

    /** Answers each connection attempt with one status, or never for `null`. */
    private fun connectWith(vararg statuses: Int?, configure: FakeGatt.() -> Unit = {}) {
        `when`(phone.device.connectGatt(eq(phone.context), eq(false), any(), eq(BluetoothDevice.TRANSPORT_LE)))
            .thenAnswer { call ->
                val status = statuses[attempts.size]
                val gatt = FakeGatt(call.getArgument(2)).apply(configure)
                attempts += gatt
                // Android can also answer before it returns.
                if (status != null) {
                    val state = if (status == OK) BluetoothProfile.STATE_CONNECTED else BluetoothProfile.STATE_DISCONNECTED
                    gatt.callback.onConnectionStateChange(gatt.gatt, status, state)
                }
                gatt.gatt
            }
    }

    private class FakeGatt(val callback: BluetoothGattCallback) {
        val gatt: BluetoothGatt = mock(BluetoothGatt::class.java)
        val writer = BluetoothGattCharacteristic(
            UUID.fromString(PROFILE.write),
            BluetoothGattCharacteristic.PROPERTY_WRITE or BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE, 0,
        )
        val descriptor =
            BluetoothGattDescriptor(UUID.fromString(uuid("2902")), BluetoothGattDescriptor.PERMISSION_WRITE)
        val written = mutableListOf<Pair<List<Byte>, Int>>()
        var subscription: ByteArray? = null
        var answersSubscription = true
        var answersWrites = true
        var mtuStatus = OK
        private val notifier = characteristic(PROFILE.notify, BluetoothGattCharacteristic.PROPERTY_NOTIFY)
        private val battery = characteristic(uuid("2a19"), BluetoothGattCharacteristic.PROPERTY_READ)

        init {
            notifier.addDescriptor(descriptor)
            val services = listOf(service(PROFILE.service, notifier, writer), service(uuid("180f"), battery))
            `when`(gatt.requestMtu(517)).thenAnswer {
                callback.onMtuChanged(gatt, 247, mtuStatus)
                true
            }
            `when`(gatt.discoverServices()).thenAnswer {
                for (service in services) `when`(gatt.getService(service.uuid)).thenReturn(service)
                callback.onServicesDiscovered(gatt, OK)
                true
            }
            `when`(gatt.setCharacteristicNotification(notifier, true)).thenReturn(true)
            if (Build.VERSION.SDK_INT >= 33) {
                `when`(gatt.writeDescriptor(eq(descriptor), any())).thenAnswer {
                    subscribed(it.getArgument(1))
                    BluetoothStatusCodes.SUCCESS
                }
                `when`(gatt.writeCharacteristic(eq(writer), any(), anyInt())).thenAnswer {
                    wrote(it.getArgument(1), it.getArgument(2))
                    BluetoothStatusCodes.SUCCESS
                }
                `when`(gatt.readCharacteristic(battery)).thenAnswer {
                    callback.onCharacteristicRead(gatt, battery, byteArrayOf(87), OK)
                    true
                }
            } else {
                `when`(gatt.writeDescriptor(descriptor)).thenAnswer {
                    subscribed(descriptor.value)
                    true
                }
                `when`(gatt.writeCharacteristic(writer)).thenAnswer {
                    wrote(writer.value, writer.writeType)
                    true
                }
                `when`(gatt.readCharacteristic(battery)).thenAnswer {
                    battery.value = byteArrayOf(87)
                    callback.onCharacteristicRead(gatt, battery, OK)
                    true
                }
            }
        }

        fun notify(data: ByteArray, characteristic: BluetoothGattCharacteristic = notifier) {
            if (Build.VERSION.SDK_INT >= 33) {
                callback.onCharacteristicChanged(gatt, characteristic, data)
            } else {
                characteristic.value = data
                callback.onCharacteristicChanged(gatt, characteristic)
            }
        }

        fun verifyClosed() {
            verify(gatt).disconnect()
            verify(gatt).close()
        }

        private fun subscribed(value: ByteArray) {
            subscription = value
            if (answersSubscription) callback.onDescriptorWrite(gatt, descriptor, OK)
        }

        private fun wrote(value: ByteArray, type: Int) {
            written += value.toList() to type
            if (answersWrites) callback.onCharacteristicWrite(gatt, writer, OK)
        }

        private fun characteristic(uuid: String, properties: Int) =
            BluetoothGattCharacteristic(UUID.fromString(uuid), properties, 0)

        private fun service(uuid: String, vararg characteristics: BluetoothGattCharacteristic) =
            BluetoothGattService(UUID.fromString(uuid), BluetoothGattService.SERVICE_TYPE_PRIMARY)
                .apply { characteristics.forEach { addCharacteristic(it) } }
    }
}
