package ai.rustaishop.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection

@Composable
fun RustAiShopTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    /**
     * Multiplier over the system font size, from
     * [ai.rustaishop.core.AppearanceStore]. `1f` leaves the system setting
     * alone; the app only ever scales from it, never replaces it.
     */
    fontScale: Float = 1f,
    content: @Composable () -> Unit,
) {
    val colorScheme = if (darkTheme) DarkShopColors else LightShopColors
    val density = LocalDensity.current
    CompositionLocalProvider(
        LocalLayoutDirection provides LayoutDirection.Rtl,
        // Scaling through Density rather than per-Text styles means every
        // component — including ones this app does not own — follows the
        // chosen size.
        LocalDensity provides Density(density.density, density.fontScale * fontScale),
    ) {
        MaterialTheme(
            colorScheme = colorScheme,
            typography = ShopTypography,
            shapes = ShopShapes,
            content = content,
        )
    }
}
