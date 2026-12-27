package ai.rustaishop

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.NativeBackend
import ai.rustaishop.ui.nav.AppNav
import ai.rustaishop.ui.theme.RustAiShopTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Boot the in-process Rust bridge before any ApiClient call. It mints
        // its own bearer token, so nothing is configured by hand: no Keystore
        // secret to enter, no base URL to point at.
        var startError: String? = null
        val bridgeToken = when (val r = NativeBackend.start(applicationContext)) {
            is NativeBackend.StartResult.Ok -> r.token
            is NativeBackend.StartResult.Error -> {
                android.util.Log.e("MainActivity", "bridge failed to start: ${r.message}")
                startError = r.message
                null
            }
        }

        val client = ApiClient(
            baseUrl = ApiClient.DEFAULT_BASE_URL,
            tokenProvider = { bridgeToken },
        )
        setContent {
            RustAiShopTheme {
                AppNav(client = client, startError = startError)
            }
        }
    }
}
