package ai.rustaishop

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.lifecycle.lifecycleScope
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.NativeBackend
import ai.rustaishop.ui.nav.AppNav
import ai.rustaishop.ui.theme.RustAiShopTheme
import kotlinx.coroutines.launch
import kotlinx.coroutines.flow.MutableStateFlow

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
        setContent {
            val startError = startErrorFlow.value
            RustAiShopTheme {
                AppNav(client = client, startError = startError)
            }
        }
    }
}
