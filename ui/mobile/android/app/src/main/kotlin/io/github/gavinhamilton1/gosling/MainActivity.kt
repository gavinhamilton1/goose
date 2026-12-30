package io.github.gavinhamilton1.gosling

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.key
import androidx.compose.ui.graphics.Color
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.viewmodel.compose.viewModel

private val light = lightColorScheme(
    primary = Color(0xFF1F6F66),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFCFE8E4),
    onPrimaryContainer = Color(0xFF0B2E2A),
    background = Color(0xFFFCFDFC),
    surface = Color(0xFFFCFDFC),
    surfaceContainer = Color(0xFFEEF3F1),
    surfaceContainerLow = Color(0xFFF5F8F7),
    surfaceContainerHigh = Color(0xFFEEF3F1),
    surfaceContainerHighest = Color(0xFFE3EAE8),
)

private val dark = darkColorScheme(
    primary = Color(0xFF7CCFC4),
    onPrimary = Color(0xFF00332D),
    primaryContainer = Color(0xFF1B4A44),
    onPrimaryContainer = Color(0xFFCFE8E4),
    background = Color(0xFF0F1413),
    surface = Color(0xFF0F1413),
    surfaceContainer = Color(0xFF1C2322),
    surfaceContainerLow = Color(0xFF161C1B),
    surfaceContainerHigh = Color(0xFF1C2322),
    surfaceContainerHighest = Color(0xFF27302E),
)

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Other apps mustn't cover or disguise what is being approved.
        window.setHideOverlayWindows(true)
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) dark else light) {
                Surface {
                    val session = viewModel<Session>()
                    LifecycleStartEffect(session) {
                        session.returned()
                        onStopOrDispose { session.left() }
                    }
                    when {
                        session.laptop == null -> PairingScreen(session)
                        // Each chat has its own draft and place in the text.
                        session.isInChat -> key(session.chat) { ChatScreen(session) }
                        else -> ChatListScreen(session)
                    }
                }
            }
        }
    }
}
