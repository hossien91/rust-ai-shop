package ai.rustaishop

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.KeystoreBridge
import ai.rustaishop.core.NativeBackend
import ai.rustaishop.ui.nav.AppNav
import ai.rustaishop.ui.theme.RustAiShopTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()

        // Boot the in-process Rust bridge before any ApiClient call. When the
        // native library or the plugin bundle is unavailable, fall back to the
        // Keystore-held token of an externally configured backend.
        val bridgeToken = runCatching { NativeBackend.start(applicationContext) }
            .getOrNull()
            ?: runCatching {
                KeystoreBridge.readSecretWithContext(applicationContext, "bridge_token")
            }.getOrNull()

        // Warm the Keystore cache so the per-request token provider is cheap.
        runCatching { KeystoreBridge.readSecretWithContext(applicationContext, "bridge_token") }

        val client = ApiClient(
            baseUrl = ApiClient.DEFAULT_BASE_URL,
            tokenProvider = {
                bridgeToken ?: runCatching {
                    KeystoreBridge.readSecretWithContext(applicationContext, "bridge_token")
                }.getOrNull()
            },
        )
        setContent {
            RustAiShopTheme {
                AppNav(client = client)
            }
        }
    }
}
