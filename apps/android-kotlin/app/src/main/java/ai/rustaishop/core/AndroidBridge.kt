package ai.rustaishop.core

import android.Manifest
import android.annotation.TargetApi
import android.app.Activity
import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.util.Log
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.widget.Toast
import java.io.File
import org.json.JSONObject

/**
 * The narrow JavaScript bridge exposed to the local WebView as `window.android`.
 *
 * Domain data never crosses here: the UI reads and writes the shop, plugins
 * and chat over the loopback HTTP gateway (`/call`, `/plugins`, `/health`,
 * ...). This bridge only carries what the WebView cannot obtain from HTTP:
 * the minted loopback bearer token, the engine/bootstrap lifecycle, a reload
 * request, and write/delete-only Keystore access. Secret values can be set,
 * tested for presence, or deleted, never read back.
 *
 * It also owns the five-second `uiReady` watchdog: when an `/ui/` page load
 * starts, [onUiPageStarted] arms a timer; a successful `uiReady` call from the
 * page cancels it. If the timer fires first, the shell rolls `previous` back
 * into `current` through the native store, reloads the WebView and reports
 * the failure.
 *
 * The static [exportToDownloads] entry point is called from Rust over JNI
 * when a workspace file is handed to the user. It is not exposed to the
 * WebView's JavaScript interface; files reach it through the HTTP gateway.
 */
class AndroidBridge(
    private val activity: Activity,
    private val webView: WebView,
    private val appContext: Context,
) {
    private val secretName = Regex("^[a-z0-9_.-]{1,128}$")
    private val mainHandler = Handler(Looper.getMainLooper())
    private var loadGeneration = 0L
    private var waitingGeneration = 0L
    private var watchdog: Runnable? = null

    init {
        rememberContext(appContext)
    }

    /**
     * Called on the UI thread when the WebView starts loading an `/ui/` page.
     * Rearms the ready watchdog for that page load.
     */
    fun onUiPageStarted() {
        watchdog?.let(mainHandler::removeCallbacks)
        loadGeneration += 1
        val generation = loadGeneration
        waitingGeneration = generation
        val task = Runnable { onWatchdog(generation) }
        watchdog = task
        mainHandler.postDelayed(task, UI_READY_TIMEOUT_MS)
    }

    /** Drop pending watchdog work when the activity goes away. */
    fun dispose() {
        watchdog?.let(mainHandler::removeCallbacks)
        watchdog = null
        waitingGeneration = 0
    }

    private fun onWatchdog(generation: Long) {
        if (waitingGeneration != generation) return
        waitingGeneration = 0
        watchdog = null
        if (activity.isFinishing) return
        Toast.makeText(
            activity,
            "رابط کاربری در ۵ ثانیه آماده نشد؛ بازگردانی نسخهٔ قبلی…",
            Toast.LENGTH_LONG,
        ).show()
        Thread({
            val error = NativeBackend.rollbackUi(appContext)
            mainHandler.post {
                if (activity.isFinishing || activity.isDestroyed) return@post
                if (error == null) {
                    Toast.makeText(
                        activity,
                        "نسخهٔ قبلی رابط کاربری بازگردانی شد.",
                        Toast.LENGTH_LONG,
                    ).show()
                    webView.loadUrl("${NativeBackend.BASE_URL}/ui/index.html")
                } else {
                    Toast.makeText(
                        activity,
                        "بازگردانی رابط کاربری ناموفق بود: $error",
                        Toast.LENGTH_LONG,
                    ).show()
                }
            }
        }, "rust-ai-shop-ui-rollback").start()
    }

    @JavascriptInterface
    fun token(): String = NativeBackend.token().orEmpty()

    @JavascriptInterface
    fun uiReady(version: String) {
        NativeBackend.uiReady(version.take(64))
        mainHandler.post {
            waitingGeneration = 0
            watchdog?.let(mainHandler::removeCallbacks)
            watchdog = null
        }
    }

    @JavascriptInterface
    fun reload() {
        activity.runOnUiThread { webView.reload() }
    }

    @JavascriptInterface
    fun openUi() {
        activity.runOnUiThread {
            webView.loadUrl("${NativeBackend.BASE_URL}/ui/index.html")
        }
    }

    @JavascriptInterface
    fun bootStart() {
        NativeBackend.startAsync(appContext)
    }

    @JavascriptInterface
    fun bootInstallCore() {
        NativeBackend.installCoreAsync(appContext)
    }

    @JavascriptInterface
    fun bootInstallUi() {
        NativeBackend.installUiAsync(appContext)
    }

    @JavascriptInterface
    fun bootStatus(): String {
        val status = JSONObject()
        status.put("engine", NativeBackend.engineState())
        status.put("engineError", NativeBackend.engineError() ?: JSONObject.NULL)
        status.put("tokenReady", !NativeBackend.token().isNullOrBlank())
        status.put("coreInstalled", NativeBackend.isCoreInstalled(appContext))
        status.put("coreInstalling", NativeBackend.coreInstalling())
        status.put("coreError", NativeBackend.coreError() ?: JSONObject.NULL)
        status.put("coreVersion", NativeBackend.coreVersion(appContext) ?: JSONObject.NULL)
        status.put("uiInstalled", NativeBackend.isUiInstalled(appContext))
        status.put("uiInstalling", NativeBackend.uiInstalling())
        status.put("uiError", NativeBackend.uiError() ?: JSONObject.NULL)
        status.put("uiVersion", NativeBackend.uiVersion(appContext) ?: JSONObject.NULL)
        return status.toString()
    }

    /** Whether a named secret is stored, without revealing its value. */
    @JavascriptInterface
    fun secretHas(name: String): Boolean {
        if (!secretName.matches(name)) return false
        return runCatching { KeystoreBridge.hasSecret(appContext, name) }.getOrDefault(false)
    }

    /**
     * Store or rotate a secret in the Android Keystore. Returns false on an
     * invalid name or a Keystore failure; the value is never logged.
     */
    @JavascriptInterface
    fun secretSet(name: String, value: String): Boolean {
        if (!secretName.matches(name) || value.isBlank() || value.length > 4096) return false
        return try {
            KeystoreBridge.writeSecret(appContext, name, value)
            true
        } catch (error: Throwable) {
            Log.w("AndroidBridge", "secret write failed for $name: ${error.javaClass.simpleName}")
            false
        }
    }

    /**
     * Remove a stored secret from the Android Keystore-backed store. Returns
     * false on an invalid name or a Keystore failure; the value is never
     * logged.
     */
    @JavascriptInterface
    fun secretDelete(name: String): Boolean {
        if (!secretName.matches(name)) return false
        return try {
            KeystoreBridge.deleteSecret(appContext, name)
        } catch (error: Throwable) {
            Log.w("AndroidBridge", "secret delete failed for $name: ${error.javaClass.simpleName}")
            false
        }
    }

    companion object {
        private const val TAG = "AndroidBridge"
        private const val UI_READY_TIMEOUT_MS = 5_000L
        private const val EXPORT_SUBDIR = "rustaishop"
        private const val MAX_EXPORT_NAME_CHARS = 120
        private const val MAX_EXPORT_NAME_BYTES = 200
        private const val MAX_EXTENSION_CHARS = 16
        private const val DEFAULT_EXPORT_NAME = "file.bin"
        private const val DEFAULT_MIME = "application/octet-stream"
        private const val ILLEGAL_FILENAME_CHARS = "/\\:*?\"<>|"

        @Volatile
        private var cachedAppContext: Context? = null

        /**
         * Remember the application context so the static JNI entry point can
         * reach `ContentResolver` without holding an Activity (or leaking it).
         */
        @JvmStatic
        fun rememberContext(context: Context) {
            cachedAppContext = context.applicationContext
        }

        /**
         * JNI entry point (`AndroidBridge.exportToDownloads`) used by
         * `crates/host-android` to save a workspace file for the user.
         *
         * Returns `null` once the bytes are under `Downloads/rustaishop`, or
         * a user-facing error string. Nothing is thrown across JNI and only
         * the sanitized file name is logged — never file bytes or secrets.
         */
        @JvmStatic
        fun exportToDownloads(name: String, mime: String, bytes: ByteArray): String? {
            val safeName = sanitizeExportName(name)
            val safeMime = sanitizeMime(mime)
            val context = cachedAppContext
            if (context == null) {
                Log.w(TAG, "export failed for $safeName: application context is not available")
                return "android export bridge is not initialized"
            }
            return try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    exportToDownloadsApi29(context.contentResolver, safeName, safeMime, bytes)
                } else {
                    exportToDownloadsLegacy(context, safeName, bytes)
                }
            } catch (error: Throwable) {
                Log.w(TAG, "export failed for $safeName: ${error.javaClass.simpleName}")
                "could not export $safeName: ${error.javaClass.simpleName}"
            }
        }

        /**
         * API 29+: publish into the shared Downloads collection through
         * MediaStore, staging with `IS_PENDING` and removing the entry again
         * if any step fails. No storage permission is needed for our own row.
         */
        @TargetApi(Build.VERSION_CODES.Q)
        private fun exportToDownloadsApi29(
            resolver: ContentResolver,
            name: String,
            mime: String,
            bytes: ByteArray,
        ): String? {
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, name)
                put(MediaStore.Downloads.MIME_TYPE, mime)
                put(
                    MediaStore.Downloads.RELATIVE_PATH,
                    Environment.DIRECTORY_DOWNLOADS + "/" + EXPORT_SUBDIR,
                )
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            var inserted: Uri? = null
            return try {
                val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                if (uri == null) {
                    Log.w(TAG, "export failed for $name: Downloads insert returned no uri")
                    return "could not create a Downloads entry for $name"
                }
                inserted = uri
                val stream = resolver.openOutputStream(uri)
                if (stream == null) {
                    discard(resolver, uri)
                    inserted = null
                    Log.w(TAG, "export failed for $name: Downloads entry has no output stream")
                    return "could not open the Downloads entry for $name"
                }
                stream.use { it.write(bytes) }
                val finished = ContentValues().apply {
                    put(MediaStore.Downloads.IS_PENDING, 0)
                }
                if (resolver.update(uri, finished, null, null) <= 0) {
                    discard(resolver, uri)
                    inserted = null
                    Log.w(TAG, "export failed for $name: Downloads entry could not be finalized")
                    return "could not finalize the Downloads entry for $name"
                }
                inserted = null
                Log.i(TAG, "exported $name to Downloads/$EXPORT_SUBDIR")
                null
            } catch (error: Throwable) {
                inserted?.let { discard(resolver, it) }
                Log.w(TAG, "export failed for $name: ${error.javaClass.simpleName}")
                "could not export $name to Downloads: ${error.javaClass.simpleName}"
            }
        }

        /** API 26-28: the legacy public Downloads directory needs WRITE. */
        @Suppress("DEPRECATION")
        private fun exportToDownloadsLegacy(
            context: Context,
            name: String,
            bytes: ByteArray,
        ): String? {
            if (context.checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) !=
                PackageManager.PERMISSION_GRANTED
            ) {
                Log.w(TAG, "export failed for $name: WRITE_EXTERNAL_STORAGE not granted")
                return "WRITE_EXTERNAL_STORAGE permission is required on Android 9 and older"
            }
            var temp: File? = null
            return try {
                val directory = File(
                    Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                    EXPORT_SUBDIR,
                )
                if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
                    Log.w(TAG, "export failed for $name: cannot create Downloads/$EXPORT_SUBDIR")
                    return "could not create the Downloads/$EXPORT_SUBDIR directory"
                }
                val target = File(directory, name)
                // Defense in depth: the name is already sanitized, but never
                // let a write land outside the dedicated export directory.
                val directoryPath = directory.canonicalFile
                val targetPath = target.canonicalFile
                if (targetPath.parentFile != directoryPath) {
                    Log.w(TAG, "export rejected for $name: path escapes Downloads/$EXPORT_SUBDIR")
                    return "invalid export filename"
                }
                val staged = File(directory, ".$name.${System.nanoTime()}.tmp")
                temp = staged
                staged.writeBytes(bytes)
                if (!staged.renameTo(target)) {
                    val replaced = target.exists() && target.delete() && staged.renameTo(target)
                    if (!replaced) {
                        runCatching { staged.delete() }
                        Log.w(TAG, "export failed for $name: could not move file into place")
                        return "could not finish writing $name to Downloads/$EXPORT_SUBDIR"
                    }
                }
                temp = null
                Log.i(TAG, "exported $name to Downloads/$EXPORT_SUBDIR")
                null
            } catch (error: Throwable) {
                temp?.let { runCatching { it.delete() } }
                Log.w(TAG, "export failed for $name: ${error.javaClass.simpleName}")
                "could not export $name to Downloads/$EXPORT_SUBDIR: ${error.javaClass.simpleName}"
            }
        }

        private fun discard(resolver: ContentResolver, uri: Uri) {
            runCatching { resolver.delete(uri, null, null) }
                .onFailure { Log.w(TAG, "could not remove incomplete Downloads entry: ${it.javaClass.simpleName}") }
        }

        /**
         * Reduce an untrusted display name to one safe path component: strip
         * directory separators and control characters, replace characters
         * that are illegal in file names, refuse `.`/`..`, and cap the length
         * (preserving a short extension). Falls back to `file.bin`.
         */
        private fun sanitizeExportName(rawName: String): String {
            val base = rawName.substringAfterLast('/').substringAfterLast('\\')
            val cleaned = StringBuilder(base.length)
            for (ch in base) {
                when {
                    ch.code < 0x20 || ch.code == 0x7f -> Unit
                    ch in ILLEGAL_FILENAME_CHARS -> cleaned.append('_')
                    else -> cleaned.append(ch)
                }
            }
            var name = cleaned.toString().trim().trimEnd('.', ' ')
            if (name.isEmpty() || name == "." || name == "..") name = DEFAULT_EXPORT_NAME
            val dot = name.lastIndexOf('.')
            val extension = if (dot > 0 && name.length - dot <= MAX_EXTENSION_CHARS) {
                name.substring(dot)
            } else {
                ""
            }
            val stem = if (extension.isEmpty()) name else name.substring(0, dot)
            val byteBudget = (MAX_EXPORT_NAME_BYTES - extension.toByteArray(Charsets.UTF_8).size)
                .coerceAtLeast(1)
            val charBudget = (MAX_EXPORT_NAME_CHARS - extension.length).coerceAtLeast(1)
            val truncated = StringBuilder()
            var usedBytes = 0
            var index = 0
            while (index < stem.length) {
                val codePoint = stem.codePointAt(index)
                val piece = String(Character.toChars(codePoint))
                if (truncated.length + piece.length > charBudget) break
                val size = piece.toByteArray(Charsets.UTF_8).size
                if (usedBytes + size > byteBudget) break
                truncated.append(piece)
                usedBytes += size
                index += Character.charCount(codePoint)
            }
            val result = truncated.toString() + extension
            return if (result.isEmpty() || result == "." || result == "..") {
                DEFAULT_EXPORT_NAME
            } else {
                result
            }
        }

        /** Accept only a simple printable `type/subtype`, defaulting safely. */
        private fun sanitizeMime(rawMime: String): String {
            val mime = rawMime.trim()
            val valid = mime.length in 3..128 &&
                mime.all { ch -> ch.code in 0x21..0x7e && ch != ';' && ch != ',' && ch != '"' } &&
                mime.count { it == '/' } == 1 &&
                !mime.startsWith('/') &&
                !mime.endsWith('/')
            return if (valid) mime else DEFAULT_MIME
        }
    }
}
