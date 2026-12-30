package ai.rustaishop.core

import android.app.Activity
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.widget.Toast
import org.json.JSONObject

/**
 * The narrow JavaScript bridge exposed to the local WebView as `window.android`.
 *
 * Domain data never crosses here: the UI reads and writes the shop, plugins
 * and chat over the loopback HTTP gateway (`/call`, `/plugins`, `/health`,
 * ...). This bridge only carries what the WebView cannot obtain from HTTP:
 * the minted loopback bearer token, the engine/bootstrap lifecycle, a reload
 * request, and write-only Keystore access. Secret values can be set and
 * tested for presence, never read back.
 *
 * It also owns the five-second `uiReady` watchdog: when an `/ui/` page load
 * starts, [onUiPageStarted] arms a timer; a successful `uiReady` call from the
 * page cancels it. If the timer fires first, the shell rolls `previous` back
 * into `current` through the native store, reloads the WebView and reports
 * the failure.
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
    fun bootInstallUi() {
        NativeBackend.installUiAsync(appContext)
    }

    @JavascriptInterface
    fun bootStatus(): String {
        val status = JSONObject()
        status.put("engine", NativeBackend.engineState())
        status.put("engineError", NativeBackend.engineError() ?: JSONObject.NULL)
        status.put("tokenReady", !NativeBackend.token().isNullOrBlank())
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

    private companion object {
        const val UI_READY_TIMEOUT_MS = 5_000L
    }
}
