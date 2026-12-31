package dev.h82.recorders.example.platform

import android.annotation.SuppressLint
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothStatusCodes
import android.content.Context
import android.os.Build
import java.util.UUID
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.getOrElse
import kotlinx.coroutines.delay
import uniffi.recorders_core.GattProfile
import uniffi.recorders_core.Peripheral
import uniffi.recorders_core.PlatformException
import uniffi.recorders_core.WriteKind

private const val CONNECT_ATTEMPTS = 6
private const val RETRY_DELAY_MS = 400L

/** Connections that Android gives up at once, although the next attempt often succeeds. */
private val TRANSIENT_STATUSES = setOf(62, 133, 147)

/** The largest value that Android asks for, whatever an application requests. */
private const val MTU = 517
private const val DEFAULT_MTU = 23
private const val ATT_HEADER = 3
private const val LONGEST_VALUE = 512

/** Notifications that may wait for the driver before the link counts as broken. */
private const val WAITING_NOTIFICATIONS = 4096
private val CLIENT_CONFIGURATION = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")

/**
 * One Bluetooth LE peripheral over Android's GATT client.
 *
 * It has no time limits, because the core cancels a call that takes too long.
 */
class AndroidPeripheral(context: Context, private val device: BluetoothDevice) : Peripheral {
    private val context = context.applicationContext

    @Volatile private var link: GattLink? = null

    override suspend fun connect(profile: GattProfile) = access {
        var attempt = 1
        while (true) {
            link?.close()
            val opening = GattLink(profile)
            link = opening
            try {
                return@access opening.open(context, device)
            } catch (error: Throwable) {
                // Cancellation comes here too.
                opening.close()
                val isTransient = error is GattFailure && error.step == Step.CONNECT && error.status in TRANSIENT_STATUSES
                if (!isTransient || attempt == CONNECT_ATTEMPTS) throw error
            }
            attempt += 1
            delay(RETRY_DELAY_MS)
            if (link !== opening) throw PlatformException.Disconnected()
        }
    }

    override suspend fun disconnect() {
        link?.close()
        link = null
    }

    override suspend fun maxWrite(kind: WriteKind): UInt = link().longestWrite.toUInt()

    override suspend fun write(data: ByteArray, kind: WriteKind) = access { link().write(data, kind) }

    override suspend fun receive(): ByteArray = link().receive()

    override suspend fun read(service: String, characteristic: String): ByteArray = access {
        link().read(UUID.fromString(service), UUID.fromString(characteristic))
    }

    private fun link() = link ?: throw PlatformException.Disconnected()

    private inline fun <T> access(action: () -> T): T = try {
        context.withPermissions(bluetoothPermissions, action)
    } catch (error: GattFailure) {
        throw PlatformException.Failed(error.message!!)
    }
}

private enum class Step { CONNECT, MTU, SERVICES, SUBSCRIBE, WRITE, READ }

/** Android refused to start a request (`status == null`) or reported that it failed. */
private class GattFailure(val step: Step, val status: Int?) :
    Exception("Bluetooth ${step.name.lowercase()} failed (${status ?: "not started"})")

/** One connection. Android answers one request at a time, on its own threads. */
@SuppressLint("MissingPermission")
@Suppress("DEPRECATION", "OVERRIDE_DEPRECATION")
private class GattLink(private val profile: GattProfile) : BluetoothGattCallback() {
    private class Request(val step: Step) {
        val reply = CompletableDeferred<ByteArray>()
    }

    private val notify = UUID.fromString(profile.notify)

    // Exists before the subscription, whose first notification can overtake its confirmation.
    private val notifications = Channel<ByteArray>(WAITING_NOTIFICATIONS)
    private lateinit var writer: BluetoothGattCharacteristic

    @Volatile private var mtu = DEFAULT_MTU

    private val lock = Any()
    private var gatt: BluetoothGatt? = null
    private var running: Request? = null
    private var closed = false

    /** The same for both kinds: a longer value with a response would become several packets. */
    val longestWrite get() = (mtu - ATT_HEADER).coerceAtMost(LONGEST_VALUE)

    suspend fun open(context: Context, device: BluetoothDevice) {
        val connecting = Request(Step.CONNECT)
        synchronized(lock) {
            if (closed) throw PlatformException.Disconnected()
            running = connecting
        }
        val opened = device.connectGatt(context, false, this, BluetoothDevice.TRANSPORT_LE)
            ?: throw GattFailure(Step.CONNECT, null)
        // Android can report a failure before `connectGatt` returns.
        val isLate = synchronized(lock) { closed.also { if (!it) gatt = opened } }
        if (isLate) release(opened)
        connecting.reply.await()

        try {
            request(Step.MTU) { it.requestMtu(MTU) }
        } catch (_: GattFailure) {
            // The default still works. A driver that needs more reads `maxWrite`.
        }
        request(Step.SERVICES) { it.discoverServices() }
        subscribe()
    }

    private suspend fun subscribe() {
        val service = UUID.fromString(profile.service)
        val source = characteristic(service, notify)
        writer = characteristic(service, UUID.fromString(profile.write))
        val descriptor = source.getDescriptor(CLIENT_CONFIGURATION)
            ?: throw PlatformException.Failed("$notify cannot notify")
        val value = if (source.has(BluetoothGattCharacteristic.PROPERTY_NOTIFY)) {
            BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
        } else {
            BluetoothGattDescriptor.ENABLE_INDICATION_VALUE
        }
        request(Step.SUBSCRIBE) {
            it.setCharacteristicNotification(source, true) && if (Build.VERSION.SDK_INT >= 33) {
                it.writeDescriptor(descriptor, value) == BluetoothStatusCodes.SUCCESS
            } else {
                descriptor.value = value
                it.writeDescriptor(descriptor)
            }
        }
    }

    suspend fun write(data: ByteArray, kind: WriteKind) {
        if (data.size > longestWrite) {
            // Android would cut it off silently.
            throw PlatformException.Failed("${data.size} bytes do not fit into one write of $longestWrite")
        }
        val (type, property) = when (kind) {
            WriteKind.WITH_RESPONSE ->
                BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT to BluetoothGattCharacteristic.PROPERTY_WRITE
            WriteKind.WITHOUT_RESPONSE ->
                BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE to
                    BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE
        }
        if (!writer.has(property)) throw PlatformException.Failed("${writer.uuid} does not accept $kind")
        // Without a response, Android calls back when it has room for the next value.
        request(Step.WRITE) {
            if (Build.VERSION.SDK_INT >= 33) {
                it.writeCharacteristic(writer, data, type) == BluetoothStatusCodes.SUCCESS
            } else {
                writer.writeType = type
                writer.value = data
                it.writeCharacteristic(writer)
            }
        }
    }

    suspend fun read(service: UUID, characteristic: UUID): ByteArray {
        val source = characteristic(service, characteristic)
        return request(Step.READ) { it.readCharacteristic(source) }
    }

    suspend fun receive(): ByteArray =
        notifications.receiveCatching().getOrElse { throw PlatformException.Disconnected() }

    /** Ends the link once. What already arrived can still be received. */
    fun close() = close { PlatformException.Disconnected() }

    private fun close(reason: (Step) -> Exception) {
        val (open, unanswered) = synchronized(lock) {
            if (closed) return
            closed = true
            (gatt to running).also {
                gatt = null
                running = null
            }
        }
        unanswered?.run { reply.completeExceptionally(reason(step)) }
        notifications.close()
        open?.let(::release)
    }

    private fun release(gatt: BluetoothGatt) {
        ignoringErrors { gatt.disconnect() }
        ignoringErrors { gatt.close() }
    }

    private suspend fun request(step: Step, start: (BluetoothGatt) -> Boolean): ByteArray {
        val request = Request(step)
        val open = synchronized(lock) {
            running = request
            gatt ?: throw PlatformException.Disconnected()
        }
        if (!start(open)) throw GattFailure(step, null)
        return request.reply.await()
    }

    private fun answer(step: Step, status: Int, value: ByteArray = byteArrayOf()) {
        // The recorder can also change the MTU, while another request runs.
        val request = synchronized(lock) {
            running?.takeIf { it.step == step }?.also { running = null }
        } ?: return
        if (status == BluetoothGatt.GATT_SUCCESS) {
            request.reply.complete(value)
        } else {
            request.reply.completeExceptionally(GattFailure(step, status))
        }
    }

    private fun characteristic(service: UUID, characteristic: UUID): BluetoothGattCharacteristic {
        val open = synchronized(lock) { gatt } ?: throw PlatformException.Disconnected()
        return open.getService(service)?.getCharacteristic(characteristic)
            ?: throw PlatformException.Failed("the peripheral has no characteristic $characteristic in $service")
    }

    private fun BluetoothGattCharacteristic.has(property: Int) = properties and property != 0

    override fun onConnectionStateChange(gatt: BluetoothGatt, status: Int, newState: Int) {
        when {
            status != BluetoothGatt.GATT_SUCCESS -> close {
                if (it == Step.CONNECT) GattFailure(it, status) else PlatformException.Disconnected()
            }
            newState == BluetoothProfile.STATE_CONNECTED -> answer(Step.CONNECT, status)
            newState == BluetoothProfile.STATE_DISCONNECTED -> close()
        }
    }

    override fun onMtuChanged(gatt: BluetoothGatt, mtu: Int, status: Int) {
        if (status == BluetoothGatt.GATT_SUCCESS) this.mtu = mtu
        answer(Step.MTU, status)
    }

    override fun onServicesDiscovered(gatt: BluetoothGatt, status: Int) = answer(Step.SERVICES, status)

    override fun onDescriptorWrite(gatt: BluetoothGatt, descriptor: BluetoothGattDescriptor, status: Int) =
        answer(Step.SUBSCRIBE, status)

    override fun onCharacteristicWrite(
        gatt: BluetoothGatt, characteristic: BluetoothGattCharacteristic, status: Int,
    ) = answer(Step.WRITE, status)

    override fun onCharacteristicRead(
        gatt: BluetoothGatt, characteristic: BluetoothGattCharacteristic, value: ByteArray, status: Int,
    ) = answer(Step.READ, status, value)

    override fun onCharacteristicChanged(
        gatt: BluetoothGatt, characteristic: BluetoothGattCharacteristic, value: ByteArray,
    ) {
        if (characteristic.uuid != notify || value.isEmpty()) return
        // A gap would corrupt the protocol, so a full queue ends the link.
        if (notifications.trySend(value.copyOf()).isFailure) close()
    }

    // Android 12 and older call these two instead.

    override fun onCharacteristicRead(
        gatt: BluetoothGatt, characteristic: BluetoothGattCharacteristic, status: Int,
    ) {
        if (Build.VERSION.SDK_INT < 33) {
            onCharacteristicRead(gatt, characteristic, characteristic.value ?: byteArrayOf(), status)
        }
    }

    override fun onCharacteristicChanged(gatt: BluetoothGatt, characteristic: BluetoothGattCharacteristic) {
        if (Build.VERSION.SDK_INT < 33) {
            onCharacteristicChanged(gatt, characteristic, characteristic.value ?: byteArrayOf())
        }
    }
}
