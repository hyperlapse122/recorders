// Drives the toy recorder through the generated Kotlin bindings.

import java.nio.file.Files
import java.nio.file.Path
import kotlin.system.exitProcess
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import uniffi.recorders_core.*
import uniffi.toy_driver.toyDriver
import uniffi.toy_driver.toyRecorder
import uniffi.toy_simulator.ToySimulator

/** The platform traits in Kotlin, over the simulated recorder. */
class Air(val simulator: ToySimulator) : Bluetooth, Peripheral, Hotspot {
    private val changes = MutableStateFlow(0)
    var scanError: Exception? = null
    var whatToStringShowed = ""

    override suspend fun scan(services: List<String>, duration: java.time.Duration): List<Advertisement> {
        scanError?.let { scanError = null; throw it }
        delay(duration.toMillis())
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
            simulator.nextNotification()?.let { data ->
                // A slow radio leaves time to cancel.
                val isDeleted = data.decodeToString().startsWith("DELETED")
                delay(if (isDeleted) 200.milliseconds else 1.milliseconds)
                return data
            }
            if (!simulator.isConnected()) throw PlatformException.Disconnected()
            changes.first { it != seen }
        }
    }

    override suspend fun read(service: String, characteristic: String): ByteArray =
        byteArrayOf(simulator.battery().toByte())

    override suspend fun join(access: HotspotAccess) {
        whatToStringShowed = access.toString()
        if (!simulator.join(access.ssid(), access.password())) {
            throw PlatformException.Failed("wrong password")
        }
    }

    override suspend fun leave() = simulator.leave()
}

fun check(condition: Boolean, what: String) {
    println(if (condition) "ok   $what" else "FAIL $what")
    if (!condition) exitProcess(1)
}

suspend fun failure(body: suspend () -> Unit): Exception? =
    try { body(); null } catch (error: RecorderException) { error }

suspend fun connect(air: Air, wifi: Boolean): Recorder {
    val base = RecorderClient(air, null, listOf(toyDriver("1234")))
    val client = if (wifi) base.withTransportSelector(object : TransportSelector {
        override suspend fun select(recording: Recording, remainingBytes: ULong, wifiAvailable: Boolean) =
            if (wifiAvailable) WifiTransport(air) else null
    }) else base
    val found = client.discover(java.time.Duration.ofMillis(10))
    return client.connect(found[0], IfUnregistered.FAIL)
}

fun emptyDirectory(): String = Files.createTempDirectory("recorders").toString()

/** Starts a download, cancels its coroutine after the first bytes, and resumes it. */
suspend fun cancelAndResume(recorder: Recorder, directory: String): Download = runBlocking(Dispatchers.Default) {
    val recording = recorder.recordings()[0]
    val download = launch { recorder.download(recording, directory) }
    while (recorder.nextEvent() !is Event.DownloadProgress) { }
    download.cancelAndJoin()
    check(download.isCancelled, "cancelling the coroutine cancels the download")
    check(recorder.status().battery?.percent == 87.toUByte(), "the same session answers afterward")
    recorder.download(recording, directory)
}

suspend fun bluetooth() = runBlocking(Dispatchers.Default) {
    val air = Air(ToySimulator(true, 60_000u))
    val client = RecorderClient(air, null, listOf())
    air.scanError = PlatformException.PermissionDenied("Bluetooth is off limits")
    val denied = failure { client.discover(java.time.Duration.ZERO) }
    check((denied as? RecorderException.PermissionDenied)?.reason == "Bluetooth is off limits",
        "a platform exception arrives")
    air.scanError = IllegalStateException("the radio is broken")
    val broken = failure { client.discover(java.time.Duration.ZERO) }
    check((broken as? RecorderException.Platform)?.reason?.contains("the radio is broken") == true,
        "so does any other Kotlin exception")

    val recorder = connect(air, wifi = false)
    check(recorder.serial() == "SN0042", "discover and connect")

    val download = cancelAndResume(recorder, emptyDirectory())
    val size = Files.size(Path.of(download.copy().path()))
    val requests = air.simulator.log().filter { it.startsWith("GET") }
    check(size == 60_000L && requests.size == 2, "the download resumes: $requests")

    val recordings = recorder.recordings()
    val outcomes = recorder.downloadAll(recordings, emptyDirectory())
    val copied = outcomes.map { it.download().copy().recording() }
    check(copied == recordings && copied.size == 3, "one call downloads several recordings")

    val delete = launch { recorder.delete(download.copy()) }
    while ("DELETE r1" !in air.simulator.log()) yield()
    delete.cancelAndJoin()
    check(delete.isCancelled, "the coroutine of a sent delete is cancelled at once")
    while (recorder.nextEvent() != Event.Deleted("r1")) { }
    check(!air.simulator.stores("r1"), "the session still confirms the delete in an event")

    toyRecorder(recorder).setLight(true)
    check(air.simulator.light() && toyRecorder(recorder).spareBattery()?.percent == 87.toUByte(),
        "the device-only features work")

    recorder.disconnect()
    check(failure { recorder.status() } is RecorderException.Disconnected, "disconnect ends the session")
}

suspend fun wifi() {
    val air = Air(ToySimulator(true, 600_000u))
    val recorder = connect(air, wifi = true)
    val download = cancelAndResume(recorder, emptyDirectory())
    val requests = air.simulator.log().filter { it.startsWith("TCP") }
    check(requests.size == 2, "Wi-Fi transfers use a TCP socket: $requests")
    check(download.networkNotRestored() == null && !air.simulator.hasStation(), "Wi-Fi is restored")
    check("hotspot-secret" !in air.whatToStringShowed, "toString hides the Wi-Fi password")
}

fun main() = runBlocking {
    bluetooth()
    wifi()
    println("kotlin: all checks passed")
}
