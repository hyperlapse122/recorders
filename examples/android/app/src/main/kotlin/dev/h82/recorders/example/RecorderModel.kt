package dev.h82.recorders.example

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.File
import java.time.Duration
import kotlinx.coroutines.Job
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import uniffi.recorders_core.DiscoveredRecorder
import uniffi.recorders_core.Download
import uniffi.recorders_core.Event
import uniffi.recorders_core.IfUnregistered
import uniffi.recorders_core.Phase
import uniffi.recorders_core.Recorder
import uniffi.recorders_core.RecorderClient
import uniffi.recorders_core.RecorderException
import uniffi.recorders_core.Recording
import uniffi.recorders_core.Status

private val SCAN_TIME = Duration.ofSeconds(8)

enum class Activity { SCANNING, CONNECTING, WORKING, DOWNLOADING }

data class Connected(
    val name: String,
    val status: Status,
    val recordings: List<Recording>,
    /** The verified copies on this phone, by recording. */
    val copies: Map<Recording, Download> = emptyMap(),
)

data class Progress(val id: String, val fraction: Float)

data class RecorderState(
    val activity: Activity? = null,
    /** `null` before the first scan. */
    val found: List<DiscoveredRecorder>? = null,
    val connected: Connected? = null,
    val progress: Progress? = null,
    val error: RecorderException? = null,
    val networkNotRestored: String? = null,
)

class RecorderModel(application: Application) : AndroidViewModel(application) {
    private val platform = platform(application)
    private val client = RecorderClient(platform.bluetooth, platform.hotspot, drivers())
    private val directory = File(application.filesDir, "recordings").apply { mkdirs() }
    private val mutableState = MutableStateFlow(RecorderState())
    private var recorder: Recorder? = null
    private var download: Job? = null

    val permissions = platform.permissions
    val state: StateFlow<RecorderState> = mutableState.asStateFlow()

    fun scan() = act(Activity.SCANNING) {
        val found = client.discover(SCAN_TIME)
        mutableState.update { it.copy(found = found) }
    }

    fun connect(found: DiscoveredRecorder) = act(Activity.CONNECTING) {
        // `REGISTER` would make the user the owner of a new recorder. Ask before you use it.
        val recorder = client.connect(found, IfUnregistered.FAIL)
        this.recorder = recorder
        viewModelScope.launch { followEvents(recorder) }
        val connected = Connected(recorder.model(), recorder.status(), recorder.recordings())
        mutableState.update { it.copy(connected = connected) }
    }

    fun disconnect() = act(Activity.WORKING) {
        recorder?.disconnect()
    }

    fun startOrStop() = act(Activity.WORKING) {
        val recorder = recorder ?: return@act
        val isIdle = state.value.connected?.status?.phase == Phase.Idle
        showPhase(if (isIdle) recorder.start() else recorder.stop())
        showRecordings(recorder)
    }

    fun refresh() = act(Activity.WORKING) {
        val recorder = recorder ?: return@act
        val status = recorder.status()
        change { it.copy(status = status) }
        showRecordings(recorder)
    }

    fun download(recording: Recording) {
        download = act(Activity.DOWNLOADING) {
            val copied = recorder?.download(recording, directory.path) ?: return@act
            change { it.copy(copies = it.copies + (recording to copied)) }
            mutableState.update { it.copy(networkNotRestored = copied.networkNotRestored()) }
        }
    }

    /** Keeps what arrived. The next download continues from there. */
    fun cancelDownload() {
        download?.cancel()
    }

    /** Deletes the original. The core first checks the copy on this phone again. */
    fun delete(recording: Recording) = act(Activity.WORKING) {
        val recorder = recorder ?: return@act
        val copied = state.value.connected?.copies?.get(recording) ?: return@act
        recorder.delete(copied.copy())
        showRecordings(recorder)
    }

    /** Runs one action at a time, and shows its error. */
    private fun act(activity: Activity, action: suspend () -> Unit): Job? {
        if (state.value.activity != null) return null
        mutableState.update { it.copy(activity = activity, error = null, networkNotRestored = null) }
        return viewModelScope.launch {
            try {
                action()
            } catch (error: RecorderException) {
                mutableState.update { it.copy(error = error) }
            } finally {
                mutableState.update { it.copy(activity = null, progress = null) }
            }
        }
    }

    /** Reads the events in one place until the connection ends. */
    private suspend fun followEvents(recorder: Recorder) {
        try {
            while (true) {
                // A cancelled coroutine would still take an event, and lose it.
                viewModelScope.ensureActive()
                when (val event = recorder.nextEvent()) {
                    is Event.PhaseChanged -> showPhase(event.phase)
                    is Event.BatteryChanged -> change { it.copy(status = it.status.copy(battery = event.battery)) }
                    is Event.DownloadProgress -> showProgress(event)
                    is Event.NetworkNotRestored -> mutableState.update { it.copy(networkNotRestored = event.reason) }
                    is Event.Deleted, is Event.DeleteUnconfirmed, is Event.Missed -> Unit
                }
            }
        } catch (_: RecorderException.Disconnected) {
            // The action that was running shows why.
            this.recorder = null
            mutableState.update { it.copy(connected = null, found = null) }
        }
    }

    private suspend fun showRecordings(recorder: Recorder) {
        val recordings = recorder.recordings()
        change { it.copy(recordings = recordings) }
    }

    private fun showPhase(phase: Phase) = change { it.copy(status = it.status.copy(phase = phase)) }

    private fun showProgress(event: Event.DownloadProgress) = mutableState.update {
        // Its last event can come after the download returned.
        if (it.activity != Activity.DOWNLOADING) return@update it
        val total = event.totalBytes.toFloat().coerceAtLeast(1f)
        it.copy(progress = Progress(event.id, event.bytes.toFloat() / total))
    }

    private fun change(transform: (Connected) -> Connected) =
        mutableState.update { it.copy(connected = it.connected?.let(transform)) }

    override fun onCleared() {
        // Dropping the last reference disconnects.
        recorder?.close()
        client.close()
    }
}
