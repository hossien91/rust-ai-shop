package ai.rustaishop.core

import android.content.Context
import java.io.File
import java.util.UUID

/**
 * JNI host for the Rust HTTP bridge (`crates/host-android`).
 *
 * [start] extracts the shipped `plugin.wasm` + `plugin.toml` bundle from
 * `assets/plugins/` into app-private storage, then boots `host::serve::Server`
 * in-process on `127.0.0.1`. [ai.rustaishop.core.ApiClient] therefore reaches
 * `/health`, `/tools`, `/call`, `/v1/chat/completions` and the plugin's own
 * routes with no external backend binary on the device.
 */
object NativeBackend {

    /** Bearer token the in-process bridge requires on every route but `/health`. */
    val token: String = UUID.randomUUID().toString() +
        UUID.randomUUID().toString().replace("-", "")

    private var started = false

    init {
        System.loadLibrary("host_android")
    }

    private external fun startServer(
        pluginsDir: String,
        dataDir: String,
        pluginId: String,
        port: Int,
        token: String,
    ): Boolean

    /**
     * Extract the plugin bundle and start the bridge. Idempotent: returns the
     * token once the accept loop is running, or `null` when the library is
     * missing or the bundle cannot be loaded (the shell then falls back to
     * whatever backend it had configured before).
     */
    @Synchronized
    fun start(context: Context, port: Int = 8080, pluginId: String = "store-woo"): String? {
        if (started) return token

        val root = File(context.filesDir, "plugins")
        if (!File(root, "$pluginId/plugin.wasm").exists()) {
            for (id in context.assets.list("plugins").orEmpty()) {
                val dir = File(root, id).apply { mkdirs() }
                for (name in arrayOf("plugin.toml", "plugin.wasm")) {
                    // A missing asset is not fatal here: the bridge reports the
                    // unload failure through startServer's return value.
                    runCatching {
                        context.assets.open("plugins/$id/$name").use { input ->
                            File(dir, name).outputStream().use { output -> input.copyTo(output) }
                        }
                    }
                }
            }
        }

        val data = File(context.filesDir, "bridge-data").apply { mkdirs() }
        started = runCatching {
            startServer(root.absolutePath, data.absolutePath, pluginId, port, token)
        }.getOrDefault(false)
        return token.takeIf { started }
    }
}