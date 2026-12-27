package ai.rustaishop.core

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** Which colour scheme the app uses (design `05-settings-full`, frame F). */
enum class ThemeMode { Light, Dark, System }

/** Text-size preset; the mockup offers exactly these three. */
enum class TextSize(val scale: Float) {
    Small(0.9f),
    Medium(1f),
    Large(1.15f),
}

/**
 * The appearance settings: Compose state mirrored into SharedPreferences.
 *
 * This is the one part of the settings design that needs no backend — the
 * theme and the text size live entirely in the shell — so frame F can be
 * genuinely complete instead of honest about a missing route. Changing either
 * value recomposes the whole app, because [RustAiShopTheme] reads them.
 */
object AppearanceStore {
    private const val PREFS = "appearance"
    private const val KEY_THEME = "theme_mode"
    private const val KEY_TEXT = "text_size"

    /** Observed by the theme; a write here is a write to the whole UI. */
    var themeMode: ThemeMode by mutableStateOf(ThemeMode.System)
        private set

    var textSize: TextSize by mutableStateOf(TextSize.Medium)
        private set

    /**
     * Read the persisted choice once, before the first frame is composed —
     * otherwise the app would open on the default and then jump.
     */
    fun load(context: Context) {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        themeMode = prefs.getString(KEY_THEME, null)
            ?.let { stored -> runCatching { ThemeMode.valueOf(stored) }.getOrNull() }
            ?: ThemeMode.System
        textSize = prefs.getString(KEY_TEXT, null)
            ?.let { stored -> runCatching { TextSize.valueOf(stored) }.getOrNull() }
            ?: TextSize.Medium
    }

    fun setThemeMode(context: Context, mode: ThemeMode) {
        themeMode = mode
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_THEME, mode.name)
            .apply()
    }

    fun setTextSize(context: Context, size: TextSize) {
        textSize = size
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_TEXT, size.name)
            .apply()
    }
}
