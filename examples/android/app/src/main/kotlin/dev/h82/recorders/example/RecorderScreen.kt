package dev.h82.recorders.example

import android.text.format.DateUtils
import android.text.format.Formatter
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.calculateStartPadding
import uniffi.recorders_core.DiscoveredRecorder
import uniffi.recorders_core.Phase
import uniffi.recorders_core.RecorderException
import uniffi.recorders_core.Recording

class RecorderActions(
    val scan: () -> Unit,
    val connect: (DiscoveredRecorder) -> Unit,
    val disconnect: () -> Unit,
    val startOrStop: () -> Unit,
    val refresh: () -> Unit,
    val download: (Recording) -> Unit,
    val cancelDownload: () -> Unit,
    val delete: (Recording) -> Unit,
    val openSettings: () -> Unit,
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RecorderScreen(state: RecorderState, actions: RecorderActions) {
    var deleting by remember { mutableStateOf<Recording?>(null) }
    Scaffold(topBar = { TopAppBar(title = { Text(stringResource(R.string.app_name)) }) }) { insets ->
        val direction = LocalLayoutDirection.current
        LazyColumn(
            modifier = Modifier.fillMaxSize().consumeWindowInsets(insets),
            contentPadding = PaddingValues(
                start = insets.calculateStartPadding(direction) + 16.dp,
                top = insets.calculateTopPadding(),
                end = insets.calculateEndPadding(direction) + 16.dp,
                bottom = insets.calculateBottomPadding() + 16.dp,
            ),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            item { Messages(state, actions.openSettings) }
            if (state.connected == null) {
                recorders(state, actions)
            } else {
                recorder(state, state.connected, actions, askToDelete = { deleting = it })
            }
        }
    }
    deleting?.let { recording ->
        AlertDialog(
            onDismissRequest = { deleting = null },
            title = { Text(stringResource(R.string.delete_title)) },
            text = { Text(stringResource(R.string.delete_explanation, recording.id)) },
            confirmButton = {
                TextButton(onClick = { deleting = null; actions.delete(recording) }) {
                    Text(stringResource(R.string.delete_confirm), color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = {
                TextButton(onClick = { deleting = null }) { Text(stringResource(R.string.delete_keep)) }
            },
        )
    }
}

@Composable
private fun Messages(state: RecorderState, openSettings: () -> Unit) {
    Column(Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite }) {
        if (state.activity == Activity.SCANNING || state.activity == Activity.CONNECTING) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
            Text(stringResource(if (state.activity == Activity.SCANNING) R.string.scanning else R.string.connecting))
        }
        state.error?.let {
            Text(message(it), color = MaterialTheme.colorScheme.error)
            if (it is RecorderException.PermissionDenied) {
                TextButton(onClick = openSettings) { Text(stringResource(R.string.open_settings)) }
            }
        }
        state.networkNotRestored?.let { Text(stringResource(R.string.network_not_restored, it)) }
    }
}

private fun LazyListScope.recorders(state: RecorderState, actions: RecorderActions) {
    item {
        Button(onClick = actions.scan, enabled = state.activity == null) { Text(stringResource(R.string.scan)) }
    }
    val found = state.found ?: return
    if (found.isEmpty() && state.activity == null) {
        item { Text(stringResource(R.string.nothing_found)) }
    }
    items(found, key = { it.advertisement.peripheral }) { recorder ->
        Column(Modifier.fillMaxWidth()) {
            Text(recorder.model, style = MaterialTheme.typography.titleMedium)
            Text(recorder.serial, color = MaterialTheme.colorScheme.onSurfaceVariant)
            OutlinedButton(onClick = { actions.connect(recorder) }, enabled = state.activity == null) {
                Text(stringResource(R.string.connect))
            }
        }
    }
}

private fun LazyListScope.recorder(
    state: RecorderState,
    connected: Connected,
    actions: RecorderActions,
    askToDelete: (Recording) -> Unit,
) {
    val isFree = state.activity == null
    val isIdle = connected.status.phase == Phase.Idle
    item {
        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                connected.status.name ?: connected.name,
                Modifier.semantics { heading() },
                style = MaterialTheme.typography.titleLarge,
            )
            Text(stringResource(phaseText(connected.status.phase)))
            connected.status.battery?.let { Text(stringResource(R.string.battery, it.percent.toInt())) }
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = actions.startOrStop, enabled = isFree) {
                    Text(stringResource(if (isIdle) R.string.start else R.string.stop))
                }
                OutlinedButton(onClick = actions.refresh, enabled = isFree) { Text(stringResource(R.string.refresh)) }
                OutlinedButton(onClick = actions.disconnect, enabled = isFree) {
                    Text(stringResource(R.string.disconnect))
                }
            }
        }
    }
    item {
        Text(
            stringResource(if (connected.recordings.isEmpty()) R.string.no_recordings else R.string.recordings),
            Modifier.semantics { heading() },
            style = MaterialTheme.typography.titleMedium,
        )
    }
    items(connected.recordings, key = { it.id }) { recording ->
        RecordingRow(
            recording = recording,
            isCopied = recording in connected.copies,
            progress = state.progress?.takeIf { it.id == recording.id },
            isFree = isFree,
            actions = actions,
            askToDelete = { askToDelete(recording) },
        )
    }
}

@Composable
private fun RecordingRow(
    recording: Recording,
    isCopied: Boolean,
    progress: Progress?,
    isFree: Boolean,
    actions: RecorderActions,
    askToDelete: () -> Unit,
) {
    val context = LocalContext.current
    Column(Modifier.fillMaxWidth()) {
        Text(recording.id, style = MaterialTheme.typography.titleSmall)
        val details = listOfNotNull(
            DateUtils.formatDateTime(
                context, recording.startedAt.toEpochMilli(), DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME,
            ),
            recording.duration?.let { DateUtils.formatElapsedTime(it.seconds) },
            Formatter.formatShortFileSize(context, recording.bytes.toLong()),
        )
        Text(details.joinToString(), color = MaterialTheme.colorScheme.onSurfaceVariant)
        when {
            progress != null -> {
                LinearProgressIndicator(progress = { progress.fraction }, modifier = Modifier.fillMaxWidth())
                TextButton(onClick = actions.cancelDownload) { Text(stringResource(R.string.cancel)) }
            }
            isCopied -> {
                Text(stringResource(R.string.copied))
                TextButton(onClick = askToDelete, enabled = isFree) { Text(stringResource(R.string.delete)) }
            }
            else -> OutlinedButton(onClick = { actions.download(recording) }, enabled = isFree) {
                Text(stringResource(R.string.download))
            }
        }
    }
}

private fun phaseText(phase: Phase) = when (phase) {
    Phase.Idle -> R.string.idle
    is Phase.Recording -> R.string.recording
    is Phase.Paused -> R.string.paused
}

@Composable
private fun message(error: RecorderException): String = when (error) {
    is RecorderException.PermissionDenied -> stringResource(R.string.error_permission, error.reason)
    is RecorderException.Disconnected -> stringResource(R.string.error_disconnected)
    is RecorderException.NoReply -> stringResource(R.string.error_no_reply)
    is RecorderException.Unauthorized -> stringResource(R.string.error_unauthorized)
    is RecorderException.NotRegistered -> stringResource(R.string.error_not_registered)
    is RecorderException.Busy -> stringResource(R.string.error_busy)
    is RecorderException.CopyChanged -> stringResource(R.string.error_copy_changed)
    is RecorderException.RecordingChanged -> stringResource(R.string.error_recording_changed)
    is RecorderException.UnknownOutcome -> stringResource(R.string.error_unknown_outcome)
    is RecorderException.Platform -> stringResource(R.string.error_other, error.reason)
    else -> stringResource(R.string.error_other, error.message.orEmpty())
}
