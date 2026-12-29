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
 * [start] boots `host::serve::PluginRouter` in-process on `127.0.0.1` and
 * points it at the app's private plugin directory (`<filesDir>/plugins`).
 * [ai.rustaishop.core.ApiClient] therefore reaches `/health`, `/tools`,
 * `/call`, `/v1/chat/completions`, `/plugins/...` and the plugins' own routes
 * with no external backend binary on the device. The host comes up with zero
 * plugins, so a fresh install starts with an empty registry and every plugin
 * is installed at runtime.
 *
 * No plugin bundle is shipped in the APK: `assets/plugins/` is not read and
 * nothing is extracted on start. The APK carries only the Kotlin shell and the
 * Rust host/runtime; plugin bundles come from the catalog (or an https URL the
 * user enters) through `POST /plugins/install`, and whatever `<filesDir>/plugins`
 * contains after an install, update or `DELETE /plugins/{id}` is exactly what
 * the next launch loads.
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
    // describing which step (argument read / boot) failed. Every bundle under
    // pluginsDir is loaded; with none there the router still boots so the
    // shell can install the first plugin through the bridge.
    private external fun startServer(
        pluginsDir: String,
        dataDir: String,
        port: Int,
        token: String,
    ): String?

    /**
     * Start the bridge and wait until `/live` answers (the accept loop binds
     * on a background thread, so the first client call would otherwise race
     * it and see a ConnectException).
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
                // The APK carries no plugin bundles. Plugins live only in this
                // app-private directory and are installed, enabled/disabled
                // and removed at runtime through the bridge's `/plugins/...`
                // routes (Settings → Plugins, fed by the catalog). The
                // directory only has to exist so a fresh install can list and
                // install into it.
                val root = File(context.filesDir, "plugins").apply { mkdirs() }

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
