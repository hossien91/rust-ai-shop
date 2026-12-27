package ai.rustaishop

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import ai.rustaishop.core.AppearanceStore
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.NativeBackend
import ai.rustaishop.core.ThemeMode
import ai.rustaishop.ui.nav.AppNav
import ai.rustaishop.ui.theme.RustAiShopTheme
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Boot the in-process Rust bridge before any ApiClient call. It mints
        // its own bearer token, so nothing is configured by hand: no Keystore
        // secret to enter, no base URL to point at. The startup (including the
        // /health poll) runs on a background dispatcher — network work on the
        // main thread throws NetworkOnMainThreadException.
        val bridgeTokenFlow = MutableStateFlow<String?>(null)
        val startErrorFlow = MutableStateFlow<String?>(null)
        lifecycleScope.launch {
            when (val r = NativeBackend.start(applicationContext)) {
                is NativeBackend.StartResult.Ok -> bridgeTokenFlow.value = r.token
                is NativeBackend.StartResult.Error -> {
                    android.util.Log.e("MainActivity", "bridge failed to start: ${r.message}")
                    startErrorFlow.value = r.message
                }
            }
        }

        val client = ApiClient(
            baseUrl = ApiClient.DEFAULT_BASE_URL,
            tokenProvider = { bridgeTokenFlow.value },
        )
        // Read the persisted appearance before the first frame, otherwise the
        // app opens on the default theme and then jumps to the saved one.
        AppearanceStore.load(this)

        setContent {
            // Both values are *observed*, so the first frame after startup
            // recomposes instead of freezing whatever was true at frame one.
            val token by bridgeTokenFlow.collectAsStateWithLifecycle()
            val startError by startErrorFlow.collectAsStateWithLifecycle()
            RustAiShopTheme(
                darkTheme = when (AppearanceStore.themeMode) {
                    ThemeMode.Light -> false
                    ThemeMode.Dark -> true
                    ThemeMode.System -> isSystemInDarkTheme()
                },
                fontScale = AppearanceStore.textSize.scale,
            ) {
                // AppNav builds its ViewModels in its own initial composition,
                // and their init blocks immediately call /v1/models, /tools and
                // /call. Those routes all require the bearer token, so mounting
                // the UI before the bridge hands one over fired them with no
                // Authorization header and the server answered 401. Hold the
                // shell back until the token exists; if startup failed there
                // will never be one, so report that instead of spinning.
                when {
                    token != null -> AppNav(client = client)
                    startError != null -> BridgeFailedScreen(message = startError!!)
                    else -> BridgeStartingScreen()
                }
            }
        }
    }
}

/** First frame while the bridge loads its bundles and passes `/health`. */
@Composable
private fun BridgeStartingScreen() {
    Column(
        modifier = Modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        CircularProgressIndicator()
        Text(
            "در حال راه‌اندازی سرور داخلی…",
            style = MaterialTheme.typography.bodyLarge,
            modifier = Modifier.padding(top = 20.dp),
        )
    }
}

/**
 * The bridge could not start: show the native diagnostic here rather than
 * letting the shell come up against a server that is not there (every button
 * would then fail with a connection error that says nothing about the cause).
 */
@Composable
private fun BridgeFailedScreen(message: String) {
    Column(
        modifier = Modifier.fillMaxSize().padding(24.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            "سرور داخلی اجرا نشد",
            style = MaterialTheme.typography.titleLarge,
            color = MaterialTheme.colorScheme.error,
        )
        Text(
            message,
            style = MaterialTheme.typography.bodyMedium,
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 12.dp),
        )
    }
}
