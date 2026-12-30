package ai.rustaishop.core

import android.content.Context
import android.util.Log
import java.io.File
import java.net.HttpURLConnection
import java.net.URL

/**
 * Thin JNI host for the Rust HTTP bridge (`crates/host-android`).
 *
 * The engine owns the single loopback gateway on `127.0.0.1:8080`: it loads
 * the plugins from `<filesDir>/plugins`, serves the editable UI from
 * `<filesDir>/ui/current`, and mints the bearer token in Rust. Kotlin never
 * talks to plugins or domain APIs directly — the WebView uses the same HTTP
 * routes as any other client and reads the token through `android.token()`.
 *
 * The only things crossing JNI are engine lifecycle (`startServer`), the
 * minted token, `uiReady(version)`, the first-boot UI installer, and the
 * watchdog rollback back to `previous`.
 */
object NativeBackend {
    const val PORT = 8080
    const val BASE_URL = "http://127.0.0.1:$PORT"

    private const val TAG = "NativeBackend"
    private const val LIBRARY = "host_android"
    private const val STARTUP_TIMEOUT_MS = 10_000L
    private const val PROBE_TIMEOUT_MS = 500

    private val lock = Any()
    private val libraryLock = Any()

    @Volatile private var libraryLoaded = false
    @Volatile private var libraryError: String? = null
    @Volatile private var engineState = "stopped"
    @Volatile private var engineError: String? = null
    @Volatile private var tokenValue: String? = null
    @Volatile private var uiInstalling = false
    @Volatile private var uiError: String? = null

    private external fun startServer(
        pluginsDir: String,
        dataDir: String,
        uiDir: String,
        port: Int,
    ): String?

    private external fun nativeToken(): String?

    private external fun nativeUiReady(version: String)

    private external fun nativeBootEnsureUi(uiDir: String, catalogUrl: String): String?

    private external fun nativeRollbackUi(uiDir: String): String?

    fun engineState(): String = engineState

    fun engineError(): String? = engineError

    fun token(): String? = tokenValue

    fun uiInstalling(): Boolean = uiInstalling

    fun uiError(): String? = uiError

    fun isUiInstalled(context: Context): Boolean =
        File(liveUiDir(context), "index.html").isFile

    fun uiVersion(context: Context): String? {
        val theme = runCatching {
            val value = org.json.JSONObject(File(liveUiDir(context), "theme.json").readText())
            value.optString("version").takeIf { it.isNotBlank() }
        }.getOrNull()
        if (theme != null) return theme
        return runCatching {
            File(context.filesDir, "ui/version").readText().trim().takeIf { it.isNotBlank() }
        }.getOrNull()
    }

    /** The live UI directory: `ui/current`, or the legacy flat `ui/` layout. */
    private fun liveUiDir(context: Context): File {
        val root = File(context.filesDir, "ui")
        val current = File(root, "current")
        return if (File(current, "index.html").isFile) current else root
    }

    /**
     * Start the engine on a background thread. Idempotent while starting or
     * running; after an error a retry clears the diagnostic and starts again.
     */
    fun startAsync(context: Context) {
        val appContext = context.applicationContext
        synchronized(lock) {
            if (engineState == "starting" || engineState == "running") return
            engineState = "starting"
            engineError = null
        }
        Thread({ startBlocking(appContext) }, "rust-ai-shop-engine").start()
    }

    private fun startBlocking(context: Context) {
        val libError = ensureLibrary()
        if (libError != null) {
            fail(libError)
            return
        }
        runCatching { KeystoreBridge.warm(context) }
            .onFailure { Log.w(TAG, "warming Keystore secrets failed: ${it.javaClass.simpleName}") }

        val filesDir = context.filesDir
        val pluginsDir = File(filesDir, "plugins").apply { mkdirs() }
        val dataDir = File(filesDir, "bridge-data").apply { mkdirs() }
        val uiDir = File(filesDir, "ui")

        val startError = runCatching {
            startServer(pluginsDir.absolutePath, dataDir.absolutePath, uiDir.absolutePath, PORT)
        }.getOrElse { "startServer threw ${it.javaClass.simpleName}: ${it.message.orEmpty()}" }
        if (startError != null) {
            fail(startError)
            return
        }

        val deadline = System.nanoTime() + STARTUP_TIMEOUT_MS * 1_000_000L
        var lastError: String? = null
        while (System.nanoTime() < deadline) {
            val probeError = probeLive()
            if (probeError == null) {
                val token = runCatching { nativeToken() }.getOrNull()
                if (!token.isNullOrBlank()) {
                    synchronized(lock) {
                        tokenValue = token
                        engineState = "running"
                        engineError = null
                    }
                    return
                }
                lastError = "nativeToken() returned null after /live answered"
            } else {
                lastError = probeError
            }
            try {
                Thread.sleep(150)
            } catch (interrupted: InterruptedException) {
                Thread.currentThread().interrupt()
                fail("engine startup interrupted")
                return
            }
        }
        fail(
            "bridge started but /live on 127.0.0.1:$PORT never answered within 10s" +
                (lastError?.let { " (last error: $it)" } ?: ""),
        )
    }

    private fun fail(message: String) {
        Log.e(TAG, message)
        synchronized(lock) {
            engineState = "error"
            engineError = message
        }
    }

    /** Returns null when `/live` answered 200, otherwise a short diagnostic. */
    private fun probeLive(): String? {
        val connection = (URL("$BASE_URL/live").openConnection() as HttpURLConnection)
        return try {
            connection.connectTimeout = PROBE_TIMEOUT_MS
            connection.readTimeout = PROBE_TIMEOUT_MS
            connection.requestMethod = "GET"
            connection.useCaches = false
            val code = connection.responseCode
            if (code == HttpURLConnection.HTTP_OK) null else "HTTP $code"
        } catch (error: Exception) {
            error.message ?: error.javaClass.simpleName
        } finally {
            connection.disconnect()
        }
    }

    /**
     * Ask the native bootstrap to install `ui.zip` into `<filesDir>/ui/current`.
     * An empty [catalogUrl] uses the default v2 catalog URL. Single-flight;
     * failures stay in [uiError] until the next retry starts.
     */
    fun installUiAsync(context: Context, catalogUrl: String = "") {
        val appContext = context.applicationContext
        synchronized(lock) {
            if (uiInstalling) return
            if (engineState != "running") {
                uiError = "engine is not running"
                return
            }
            uiInstalling = true
            uiError = null
        }
        Thread({
            val libError = ensureLibrary()
            val error = when {
                libError != null -> libError
                else -> runCatching {
                    nativeBootEnsureUi(File(appContext.filesDir, "ui").absolutePath, catalogUrl)
                }.getOrElse { "bootEnsureUi threw ${it.javaClass.simpleName}" }
            }
            synchronized(lock) {
                uiError = error
                uiInstalling = false
            }
            if (error != null) Log.e(TAG, "UI install failed: $error")
        }, "rust-ai-shop-ui").start()
    }

    /** Forward the WebView's loaded UI version to the native host. */
    fun uiReady(version: String) {
        val libError = ensureLibrary()
        if (libError != null) {
            Log.w(TAG, "uiReady ignored: $libError")
            return
        }
        runCatching { nativeUiReady(version) }
            .onFailure { Log.w(TAG, "uiReady failed: ${it.javaClass.simpleName}") }
    }

    /**
     * Restore `previous` into `current` after the UI failed its ready
     * watchdog. Blocking; call from a background thread. Returns null on
     * success or a diagnostic string on failure.
     */
    fun rollbackUi(context: Context): String? {
        val libError = ensureLibrary()
        if (libError != null) return libError
        return runCatching {
            nativeRollbackUi(File(context.filesDir, "ui").absolutePath)
        }.getOrElse { "nativeRollbackUi threw ${it.javaClass.simpleName}" }
    }

    /** Returns null on success (library loaded), otherwise a diagnostic. */
    private fun ensureLibrary(): String? {
        if (libraryLoaded) return null
        synchronized(libraryLock) {
            if (libraryLoaded) return null
            libraryError?.let { return it }
            return try {
                System.loadLibrary(LIBRARY)
                libraryLoaded = true
                null
            } catch (error: Throwable) {
                val message = "loading lib$LIBRARY.so failed: ${error.javaClass.simpleName}: ${error.message.orEmpty()}"
                libraryError = message
                Log.e(TAG, message)
                message
            }
        }
    }
}
