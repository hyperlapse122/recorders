package dev.h82.recorders.example

import android.content.Context
import java.time.Duration
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import uniffi.recorders_core.Advertisement
import uniffi.recorders_core.Bluetooth
import uniffi.recorders_core.GattProfile
import uniffi.recorders_core.Hotspot
import uniffi.recorders_core.HotspotAccess
import uniffi.recorders_core.ManufacturerData
import uniffi.recorders_core.Peripheral
import uniffi.recorders_core.PlatformException
import uniffi.recorders_core.WriteKind
import uniffi.toy_simulator.ToySimulator

fun platform(@Suppress("UNUSED_PARAMETER") context: Context) =
    SimulatedRecorder().let { Platform(bluetooth = it, hotspot = it, permissions = emptyList()) }

/** The platform traits over a recorder that exists only in memory. */
private class SimulatedRecorder : Bluetooth, Peripheral, Hotspot {
    private val simulator = ToySimulator(true, 2_000_000u)
    private val changes = MutableStateFlow(0)

    override suspend fun scan(services: List<String>, duration: Duration): List<Advertisement> {
        delay(1_000)
        val data = ManufacturerData(0xffffu, simulator.advertisement())
        return listOf(Advertisement("toy", "Toy", listOf(data), -40))
    }

    override fun peripheral(peripheral: String): Peripheral = this

    override suspend fun connect(profile: GattProfile) {
        if (!simulator.connect()) throw PlatformException.Disconnected()
    }

    override suspend fun disconnect() {
        simulator.disconnect()
        changes.update { it + 1 }
    }

    override suspend fun maxWrite(kind: WriteKind): UInt = 180u

    override suspend fun write(data: ByteArray, kind: WriteKind) {
        simulator.write(data)
        changes.update { it + 1 }
    }

    override suspend fun receive(): ByteArray {
        while (true) {
            val seen = changes.value
            simulator.nextNotification()?.let { return it }
            if (!simulator.isConnected()) throw PlatformException.Disconnected()
            changes.first { it != seen }
        }
    }

    override suspend fun read(service: String, characteristic: String) = byteArrayOf(simulator.battery().toByte())

    override suspend fun join(access: HotspotAccess) {
        if (!simulator.join(access.ssid(), access.password())) throw PlatformException.Failed("wrong password")
    }

    override suspend fun leave() = simulator.leave()
}
