package dev.h82.recorders.example

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts.RequestMultiplePermissions
import androidx.activity.viewModels
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.collectAsStateWithLifecycle

class MainActivity : ComponentActivity() {
    private val model by viewModels<RecorderModel>()

    // Scans also after a refusal, because the scan then reports what is missing.
    private val askThenScan = registerForActivityResult(RequestMultiplePermissions()) { model.scan() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            val state by model.state.collectAsStateWithLifecycle()
            ExampleTheme {
                RecorderScreen(
                    state = state,
                    actions = RecorderActions(
                        scan = { askThenScan.launch(model.permissions.toTypedArray()) },
                        connect = { model.connect(it) },
                        disconnect = { model.disconnect() },
                        startOrStop = { model.startOrStop() },
                        refresh = { model.refresh() },
                        download = { model.download(it) },
                        cancelDownload = { model.cancelDownload() },
                        delete = { model.delete(it) },
                        openSettings = ::openSettings,
                    ),
                )
            }
        }
    }

    private fun openSettings() = startActivity(
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)),
    )
}

@Composable
private fun ExampleTheme(content: @Composable () -> Unit) {
    val context = LocalContext.current
    val isDark = isSystemInDarkTheme()
    val colors = when {
        android.os.Build.VERSION.SDK_INT < 31 -> if (isDark) darkColorScheme() else lightColorScheme()
        isDark -> dynamicDarkColorScheme(context)
        else -> dynamicLightColorScheme(context)
    }
    MaterialTheme(colorScheme = colors, content = content)
}
