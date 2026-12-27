package ai.rustaishop

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.KeystoreBridge
import ai.rustaishop.ui.nav.AppNav
import ai.rustaishop.ui.theme.RustAiShopTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Warm the Keystore cache so the per-request token provider is cheap.
        runCatching { KeystoreBridge.readSecretWithContext(applicationContext, "bridge_token") }
        val client = ApiClient(
            baseUrl = ApiClient.DEFAULT_BASE_URL,
            tokenProvider = {
                runCatching { KeystoreBridge.readSecretWithContext(applicationContext, "bridge_token") }.getOrNull()
            },
        )
        setContent {
            RustAiShopTheme {
                AppNav(client = client)
            }
        }
    }
}
