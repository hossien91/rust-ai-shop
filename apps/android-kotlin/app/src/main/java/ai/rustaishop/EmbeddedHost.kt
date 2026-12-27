package ai.rustaishop

import android.content.Context
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.KeystoreBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

/**
 * JNI bridge to the embedded Rust host (`crates/host-android`, library
 * `libhost_android.so`).
 *
 * ## Expected Rust exports (contract for the Rust side)
 *
 * Standard JNI naming for an `object` in package `ai.rustaishop`. The
 * methods are instance methods, so the second JNI argument is the
 * `NativeHost` singleton (`jobject`), not a `jclass`:
 *
 * Kotlin:
 * ```
 * external fun startServer(dataDir: String, pluginsDir: String, token: String?): Boolean
 * external fun serverHealth(): String?
 * ```
 *
 * Rust (jni crate 0.22) must export exactly:
 * ```
 * Java_ai_rustaishop_NativeHost_startServer
 *   extern "system" fn...(env: JNIEnv<'_>, _this: JObject<'_>,
 *                        data_dir: JString<'_>, plugins_dir: JString<'_>,
 *                        token: JString<'_>) -> jboolean
 *   // JNI signature: (Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z
 *   // `token` may be a null jstring when no bridge token is configured.
 * Java_ai_rustaishop_NativeHost_serverHealth
 *   extern "system" fn...(env: JNIEnv<'_>, _this: JObject<'_>) -> JString<'_>
 *   // JNI signature: ()Ljava/lang/String;
 *   // Returns a value-free status string (never secrets), or null.
 * ```
 *
 * `JNI_OnLoad` is already exported by `host-android` and runs when
 * [load] calls `System.loadLibrary("host_android")`. `startServer` is
 * expected to spawn the HTTP server and return promptly; Kotlin calls it
 * on `Dispatchers.IO` regardless. Rust secret reads go through
 * `ai.rustaishop.hostandroid.KeystoreBridge.readSecret` (see that file);
 * the cache must be warmed before start (see [EmbeddedHostStarter]).
 *
 * ## Extraction contract (assets side)
 *
 * Bundled plugins/data are extracted into `filesDir/plugins` and
 * `filesDir/data`. Readiness is signalled by a non-empty `plugins`
 * directory or a `.extracted` marker file inside it; Kotlin waits a
 * bounded time for either, then starts anyway.
 *
 * Loading is defensive: if the `.so` is missing (wrong ABI, not yet
 * built), [load] reports [LoadState.Failed] and the app keeps running
 * in degraded mode instead of crashing.
 */
object NativeHost {

    const val LIB_NAME = "host_android"

    /** Result of loading `libhost_android.so`. */
    sealed interface LoadState {
        object Loaded : LoadState
        data class Failed(val reason: String) : LoadState
    }

    /** Outcome of a [start] attempt. Carries no secret values. */
    sealed interface StartResult {
        object Started : StartResult
        object LibraryMissing : StartResult
        data class Refused(val reasonFa: String) : StartResult
    }

    private val lock = Any()
    private val nativeStarted = AtomicBoolean(false)

    @Volatile
    private var loadState: LoadState? = null

    /**
     * Load the native library exactly once. Never throws. A failure is
     * reported as [LoadState.Failed] with a short, secret-free reason.
     */
    fun load(): LoadState = synchronized(lock) {
        loadState?.let { return@synchronized it }
        val state = try {
            System.loadLibrary(LIB_NAME)
            LoadState.Loaded
        } catch (e: UnsatisfiedLinkError) {
            LoadState.Failed(shortReason(e))
        } catch (e: Exception) {
            LoadState.Failed(shortReason(e))
        }
        loadState = state
        state
    }

    fun isLoaded(): Boolean = loadState is LoadState.Loaded

    private fun shortReason(e: Throwable): String =
        (e.message?.takeIf { it.isNotBlank() } ?: e.javaClass.simpleName).take(140)

    // -- Native entry points (see class KDoc for the Rust contract). --
    // Call via start()/healthStatus(); calling these directly when the
    // library is not loaded throws UnsatisfiedLinkError.

    external fun startServer(dataDir: String, pluginsDir: String, token: String?): Boolean

    external fun serverHealth(): String?

    /**
     * Start the embedded server once. Subsequent calls after a
     * successful start return [StartResult.Started] without re-entering
     * native code (the Rust side should still be idempotent, but Kotlin
     * absorbs duplicate launches, e.g. on configuration change).
     *
     * [token] is used for this call only and is never stored here.
     */
    fun start(dataDir: String, pluginsDir: String, token: String?): StartResult =
        synchronized(lock) {
            if (!isLoaded()) return@synchronized StartResult.LibraryMissing
            if (nativeStarted.get()) return@synchronized StartResult.Started
            val ok = runCatching { startServer(dataDir, pluginsDir, token) }
                .getOrElse {
                    return@synchronized StartResult.Refused(
                        "خطای native هنگام شروع سرور (${it.javaClass.simpleName})",
                    )
                }
            if (ok) {
                nativeStarted.set(true)
                StartResult.Started
            } else {
                StartResult.Refused("سرور native مقدار false برگرداند")
            }
        }

    /** One-shot native status string for diagnostics; null when unavailable. */
    fun healthStatus(): String? =
        if (!isLoaded()) null else runCatching { serverHealth() }.getOrNull()
}

/** UI-visible state of the embedded host startup. Never holds secrets. */
enum class EmbeddedHostState { STARTING, RUNNING, RUNNING_NO_TOKEN, DEGRADED }

data class EmbeddedHostStatus(
    val state: EmbeddedHostState,
    /** User-facing Persian message for [EmbeddedHostState.DEGRADED]. */
    val messageFa: String? = null,
    /** Whether a bridge token was present (the value itself is never exposed). */
    val tokenPresent: Boolean = false,
)

/**
 * One-shot embedded-host startup sequence, run from `AppNav` on launch:
 * load library -> warm Keystore cache -> ensure data/plugins dirs ->
 * bounded wait for asset extraction -> start native server -> single
 * `GET /health` check via [ApiClient]. No periodic polling anywhere.
 *
 * The bridge token string exists only as a local for the duration of
 * this call: it is passed to `NativeHost.startServer` and then dropped.
 * It is never logged, stored in state, or shown in the UI (only
 * [EmbeddedHostStatus.tokenPresent] is exposed).
 */
object EmbeddedHostStarter {

    const val BRIDGE_TOKEN_NAME = "bridge_token"
    const val DATA_DIR = "data"
    const val PLUGINS_DIR = "plugins"
    const val EXTRACTED_MARKER = ".extracted"

    private const val MAX_WAIT_MS = 2_500L
    private const val POLL_INTERVAL_MS = 200L

    suspend fun startEmbeddedHost(context: Context, client: ApiClient): EmbeddedHostStatus =
        withContext(Dispatchers.IO) {
            val load = NativeHost.load()
            if (load is NativeHost.LoadState.Failed) {
                return@withContext EmbeddedHostStatus(
                    state = EmbeddedHostState.DEGRADED,
                    messageFa = "سرور داخلی در دسترس نیست: کتابخانهٔ بومی " +
                        "(${NativeHost.LIB_NAME}) بارگذاری نشد. " +
                        "برنامه بدون سرور ادامه می‌یابد. (${load.reason})",
                )
            }

            // Warm the in-memory Keystore cache so Rust reads
            // (KeystoreSecrets via KeystoreBridge.readSecret) hit it.
            // A blank/absent token means the server starts with
            // token=None, which is acceptable on loopback; the UI says so.
            val token = runCatching {
                KeystoreBridge.readSecretWithContext(context, BRIDGE_TOKEN_NAME)
            }.getOrNull()
            val tokenPresent = !token.isNullOrBlank()

            val dataDir = File(context.filesDir, DATA_DIR).apply { mkdirs() }
            val pluginsDir = File(context.filesDir, PLUGINS_DIR).apply { mkdirs() }
            awaitPluginsReady(pluginsDir)

            when (val result = NativeHost.start(
                dataDir = dataDir.absolutePath,
                pluginsDir = pluginsDir.absolutePath,
                token = token?.takeIf { it.isNotBlank() },
            )) {
                NativeHost.StartResult.Started -> checkHealthOnce(client, tokenPresent)
                NativeHost.StartResult.LibraryMissing -> EmbeddedHostStatus(
                    state = EmbeddedHostState.DEGRADED,
                    messageFa = "سرور داخلی در دسترس نیست: کتابخانهٔ بومی بارگذاری نشد. برنامه بدون سرور ادامه می‌یابد.",
                    tokenPresent = tokenPresent,
                )
                is NativeHost.StartResult.Refused -> EmbeddedHostStatus(
                    state = EmbeddedHostState.DEGRADED,
                    messageFa = "سرور داخلی شروع نشد. برنامه بدون سرور ادامه می‌یابد. (${result.reasonFa})",
                    tokenPresent = tokenPresent,
                )
            }
            // `token` deliberately goes out of scope above; nothing here
            // retained it (no field, no Compose state, no logging).
        }

    /**
     * Single post-start health check (`GET /health`). This is the ONLY
     * health probe of the startup sequence — no retry/polling loop.
     */
    private suspend fun checkHealthOnce(client: ApiClient, tokenPresent: Boolean): EmbeddedHostStatus =
        when (val health = client.health()) {
            is CallResult.Ok ->
                if (health.value.isHealthy) {
                    EmbeddedHostStatus(
                        state = if (tokenPresent) {
                            EmbeddedHostState.RUNNING
                        } else {
                            EmbeddedHostState.RUNNING_NO_TOKEN
                        },
                        tokenPresent = tokenPresent,
                    )
                } else {
                    degraded("سرور داخلی اجرا شد ولی سالم گزارش نشد (پلاگین ناسالم).", tokenPresent)
                }
            is CallResult.Error -> degraded(
                "سرور داخلی اجرا شد ولی پاسخ سلامت (/health) دریافت نشد.",
                tokenPresent,
            )
            is CallResult.ApprovalRequired -> degraded(
                "خطای غیرمنتظره در بررسی سلامت سرور داخلی.",
                tokenPresent,
            )
        }

    private fun degraded(messageFa: String, tokenPresent: Boolean): EmbeddedHostStatus {
        // Native status text is value-free by contract (see NativeHost KDoc).
        val native = NativeHost.healthStatus()
            ?.trim()
            ?.takeIf { it.isNotEmpty() }
            ?.take(160)
        return EmbeddedHostStatus(
            state = EmbeddedHostState.DEGRADED,
            messageFa = if (native != null) "$messageFa (native: $native)" else messageFa,
            tokenPresent = tokenPresent,
        )
    }

    /** Ready when extraction produced content or wrote the marker file. */
    internal fun isPluginsReady(pluginsDir: File): Boolean =
        File(pluginsDir, EXTRACTED_MARKER).exists() ||
            pluginsDir.listFiles()?.isNotEmpty() == true

    private suspend fun awaitPluginsReady(pluginsDir: File) {
        val deadline = System.currentTimeMillis() + MAX_WAIT_MS
        while (!isPluginsReady(pluginsDir) && System.currentTimeMillis() < deadline) {
            delay(POLL_INTERVAL_MS)
        }
    }
}
