package ai.rustaishop.core

import android.content.Context
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.UUID

/**
 * JNI host for the Rust HTTP bridge (`crates/host-android`).
 *
 * [start] seeds each shipped `plugin.wasm` + `plugin.toml` bundle from
 * `assets/plugins/` into app-private storage once, then boots
 * `host::serve::Server` in-process on `127.0.0.1`. [ai.rustaishop.core.ApiClient]
 * therefore reaches `/health`, `/tools`, `/call`, `/v1/chat/completions` and the
 * plugins' own routes with no external backend binary on the device. Every
 * extracted bundle is loaded, so the store plugin and the model provider share
 * one socket.
 *
 * Seeding is recorded per bundle id in `<filesDir>/plugins/.shipped`: a bundle
 * that is already on disk is never overwritten again, so a plugin installed or
 * updated through `POST /plugins/install` (or removed through
 * `DELETE /plugins/{id}`) keeps that state across app restarts. A bundle newly
 * added to the APK's assets is still extracted on the next launch.
 *
 * On failure the native side returns a diagnostic string (which step failed);
 * it is logged under the `NativeBackend` tag and returned to the caller as
 * [StartResult.Error] instead of the bare boolean the old version used, so a
 * broken bundle no longer surfaces later as a client `ConnectException`.
 */
object NativeBackend {

    private const val TAG = "NativeBackend"

    /** Bearer token the in-process bridge requires on every route but `/health`. */
    val token: String = UUID.randomUUID().toString() +
        UUID.randomUUID().toString().replace("-", "")

    private var started = false

    // Suspending functions cannot use @Synchronized; a Mutex keeps startup
    // single-flight without blocking a thread while the caller suspends.
    private val startMutex = Mutex()

    private val loadError: Throwable? = runCatching {
        System.loadLibrary("host_android")
    }.exceptionOrNull()

    /** Result of [start]: [Ok] carries the token, [Error] the diagnostic. */
    sealed interface StartResult {
        data class Ok(val token: String) : StartResult
        data class Error(val message: String) : StartResult
    }

    // Returns null once the accept loop is spawned, or a diagnostic string
    // describing which step (argument read / plugin load) failed. Every bundle
    // under pluginsDir is loaded, so `store-woo` and the model provider are
    // both reachable on the one socket.
    private external fun startServer(
        pluginsDir: String,
        dataDir: String,
        port: Int,
        token: String,
    ): String?

    /**
     * Extract the plugin bundles, start the bridge and wait until `/live`
     * answers (the accept loop binds on a background thread, so the first
     * client call would otherwise race it and see a ConnectException).
     * Idempotent: once [StartResult.Ok] is returned the token is reused.
     *
     * This is a suspend fun running its network poll on [Dispatchers.IO]:
     * calling `HttpURLConnection` from the main thread throws
     * `NetworkOnMainThreadException`, which a `runCatching` would silently
     * swallow into "never healthy" — exactly the failure this avoids.
     */
    suspend fun start(context: Context, port: Int = 8080): StartResult =
        startMutex.withLock {
            if (started) return@withLock StartResult.Ok(token)
            loadError?.let {
                return@withLock StartResult.Error(
                    "native bridge library unavailable: ${it.message}",
                )
            }

            withContext(Dispatchers.IO) {
                val root = File(context.filesDir, "plugins").apply { mkdirs() }
                val shipped = context.assets.list("plugins").orEmpty()
                // Seed each shipped bundle exactly once. The marker records the
                // ids already extracted, so a runtime install/update/uninstall
                // is never undone by the next launch while a bundle added to
                // the APK in an app update is still picked up.
                val marker = File(root, ".shipped")
                val seeded: MutableSet<String> = mutableSetOf()
                if (marker.isFile) {
                    runCatching {
                        marker.readLines().filter { it.isNotBlank() }.forEach { seeded.add(it) }
                    }.onFailure { e -> Log.w(TAG, "could not read plugin seed marker: ${e.message}") }
                }
                val toSeed = shipped.filter { it !in seeded }
                if (toSeed.isNotEmpty()) {
                    for (id in toSeed) {
                        val dir = File(root, id).apply { mkdirs() }
                        for (name in arrayOf("plugin.toml", "plugin.wasm")) {
                            // A missing asset is reported by the bridge load step below.
                            runCatching {
                                context.assets.open("plugins/$id/$name").use { input ->
                                    File(dir, name).outputStream().use { output -> input.copyTo(output) }
                                }
                            }.onFailure { e -> Log.w(TAG, "could not extract $id/$name: ${e.message}") }
                        }
                        if (File(dir, "plugin.toml").isFile && File(dir, "plugin.wasm").isFile) {
                            seeded.add(id)
                        }
                    }
                    runCatching { marker.writeText(seeded.sorted().joinToString("\n")) }
                        .onFailure { e -> Log.w(TAG, "could not write plugin seed marker: ${e.message}") }
                }

                val data = File(context.filesDir, "bridge-data").apply { mkdirs() }
                // JNI reads secrets through the Context-free KeystoreBridge
                // path, which only sees the in-memory cache. Warm it first so
                // keys stored on an earlier run reach the plugins; otherwise a
                // secret is invisible until something reads it with a Context.
                KeystoreBridge.warm(context)
                val diagnostic = runCatching {
                    startServer(root.absolutePath, data.absolutePath, port, token)
                }.getOrElse { e ->
                    Log.e(TAG, "startServer threw", e)
                    "native startServer threw: ${e.message}"
                }
                if (diagnostic != null) {
                    Log.e(TAG, "bridge did not start: $diagnostic")
                    return@withContext StartResult.Error(diagnostic)
                }

                // The loop binds on a background thread; poll /live until it
                // answers (or give up loudly so the UI says why). /live, not
                // /health: the plugin health check does a real upstream
                // round-trip that can outlast this probe's read timeout and
                // make a healthy bridge look dead on a slow network.
                val deadline = System.currentTimeMillis() + 10_000
                var lastError: String? = null
                while (System.currentTimeMillis() < deadline) {
                    val healthy = runCatching {
                        (URL("http://127.0.0.1:$port/live").openConnection() as HttpURLConnection)
                            .run { connectTimeout = 500; readTimeout = 500; responseCode in 200..299 }
                    }.onFailure { e -> lastError = "${e.javaClass.simpleName}: ${e.message}" }
                     .getOrDefault(false)
                    if (healthy) {
                        started = true
                        Log.i(TAG, "bridge healthy on 127.0.0.1:$port")
                        return@withContext StartResult.Ok(token)
                    }
                    delay(150)
                }
                val message = "bridge started but /live on 127.0.0.1:$port never answered within 10s" +
                    (lastError?.let { " (last error: $it)" } ?: "")
                Log.e(TAG, message)
                StartResult.Error(message)
            }
        }
}
