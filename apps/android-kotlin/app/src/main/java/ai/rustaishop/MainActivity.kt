package ai.rustaishop

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Color
import android.graphics.Bitmap
import android.os.Bundle
import android.view.ViewGroup
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import ai.rustaishop.core.AndroidBridge
import ai.rustaishop.core.NativeBackend

/**
 * The fixed Android shell.
 *
 * There is no compiled UI here: [WebView] first loads the tiny asset
 * `boot.html`, which starts the Rust engine and (on a fresh install) asks it
 * to fetch `ui.zip` from catalog v2. Once `<filesDir>/ui/current/index.html` exists
 * the WebView opens `http://127.0.0.1:8080/ui/index.html`; every page and
 * style after that comes from disk and can be edited without rebuilding the
 * APK. The UI polls `/ui/status` to reload when the agent applies or rolls
 * back an edit, and [AndroidBridge] restores `previous` if a freshly loaded UI
 * never calls `uiReady` within five seconds.
 */
class MainActivity : Activity() {
    private lateinit var webView: WebView
    private lateinit var bridge: AndroidBridge

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        webView = WebView(this).apply {
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
            setBackgroundColor(Color.rgb(238, 244, 251))
        }
        setContentView(webView)

        webView.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = true
            allowContentAccess = false
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            cacheMode = WebSettings.LOAD_NO_CACHE
            setSupportZoom(false)
            builtInZoomControls = false
            displayZoomControls = false
            mediaPlaybackRequiresUserGesture = true
        }

        webView.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean =
                !isAllowed(request.url.toString())

            override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
                super.onPageStarted(view, url, favicon)
                if (url.startsWith("${NativeBackend.BASE_URL}/ui/")) {
                    bridge.onUiPageStarted()
                }
            }

            override fun onPageFinished(view: WebView, url: String) {
                super.onPageFinished(view, url)
                // boot.html is only a launcher; once the editable UI is up,
                // Back should leave the app instead of returning to the boot
                // page (which would immediately reopen the UI again).
                if (url.startsWith("${NativeBackend.BASE_URL}/ui/")) {
                    view.clearHistory()
                }
            }
        }

        bridge = AndroidBridge(this, webView, applicationContext)
        webView.addJavascriptInterface(
            bridge,
            "android",
        )
        webView.loadUrl("file:///android_asset/boot.html")

        // Start immediately; boot.html polls bootStatus and its own
        // bootStart() call is idempotent.
        NativeBackend.startAsync(applicationContext)
    }

    private fun isAllowed(url: String): Boolean =
        url.startsWith("${NativeBackend.BASE_URL}/") ||
            url.startsWith("http://localhost:${NativeBackend.PORT}/") ||
            url.startsWith("file:///android_asset/")

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        if (webView.canGoBack()) {
            webView.goBack()
        } else {
            super.onBackPressed()
        }
    }

    override fun onDestroy() {
        bridge.dispose()
        webView.removeJavascriptInterface("android")
        webView.destroy()
        super.onDestroy()
    }
}
