package ai.rustaishop.ui.theme

import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.ui.graphics.Color

// Palette from design/ui-map.html + design/screens/01-main.html
val ShopPrimary = Color(0xFF2563EB)
val ShopPrimaryDark = Color(0xFF1D4ED8)
val ShopPrimaryLight = Color(0xFF60A5FA)
val ShopCyan = Color(0xFF38BDF8)
val ShopBg = Color(0xFFEEF4FB)
val ShopInk = Color(0xFF1E293B)
val ShopMuted = Color(0xFF64748B)
val ShopLine = Color(0xFFD7E0EA)
val ShopCard = Color(0xFFFFFFFF)
val ShopChip = Color(0xFFE3ECFB)
val ShopAmber = Color(0xFFB26A00)
val ShopAmberBg = Color(0xFFFFF6E8)
val ShopRed = Color(0xFFB3261E)
val ShopRedBg = Color(0xFFFDECEA)
val ShopSuccess = Color(0xFF15803D)
val ShopSuccessBg = Color(0xFFE3F5E9)
val ShopWarning = Color(0xFFB26A00)
val ShopWarningBg = Color(0xFFFFF3D6)
/** Field background — `.field` in the settings mockups. */
val ShopInput = Color(0xFFFBFDFF)
/** Connected / affirmative green: proxy connected, copy confirmed. */
val ShopGreen = Color(0xFF16A34A)
/** The full-width `🔄 بروز‌رسانی` bar under every shop section. */
val ShopRefresh = Color(0xFF22C55E)
/** Border of the amber `.note` callout. */
val ShopAmberLine = Color(0xFFF0D9AE)

private val LightColors = lightColorScheme(
    primary = ShopPrimary,
    onPrimary = Color.White,
    primaryContainer = ShopChip,
    onPrimaryContainer = ShopPrimaryDark,
    secondary = ShopPrimaryLight,
    onSecondary = Color.White,
    secondaryContainer = ShopChip,
    onSecondaryContainer = ShopPrimaryDark,
    tertiary = ShopAmber,
    onTertiary = Color.White,
    tertiaryContainer = ShopAmberBg,
    onTertiaryContainer = ShopAmber,
    error = ShopRed,
    onError = Color.White,
    errorContainer = ShopRedBg,
    onErrorContainer = ShopRed,
    background = ShopBg,
    onBackground = ShopInk,
    surface = ShopCard,
    onSurface = ShopInk,
    surfaceVariant = ShopChip,
    onSurfaceVariant = ShopMuted,
    outline = ShopLine,
    outlineVariant = ShopLine,
    surfaceContainer = ShopCard,
    surfaceContainerHigh = Color(0xFFF6F9FF),
)

private val DarkColors = darkColorScheme(
    primary = Color(0xFF60A5FA),
    onPrimary = Color(0xFF0B1B33),
    primaryContainer = Color(0xFF1E3A5F),
    onPrimaryContainer = Color(0xFFDBEAFE),
    secondary = ShopCyan,
    onSecondary = Color(0xFF0B1B33),
    secondaryContainer = Color(0xFF1E3A5F),
    onSecondaryContainer = Color(0xFFDBEAFE),
    tertiary = Color(0xFFFFB84D),
    onTertiary = Color(0xFF2B1A00),
    tertiaryContainer = Color(0xFF3A2A00),
    onTertiaryContainer = Color(0xFFFFB84D),
    error = Color(0xFFFFB4AB),
    onError = Color(0xFF690005),
    errorContainer = Color(0xFF93000A),
    onErrorContainer = Color(0xFFFFB4AB),
    background = Color(0xFF0F172A),
    onBackground = Color(0xFFE2E8F0),
    surface = Color(0xFF1E293B),
    onSurface = Color(0xFFE2E8F0),
    surfaceVariant = Color(0xFF334155),
    onSurfaceVariant = Color(0xFF94A3B8),
    outline = Color(0xFF475569),
    outlineVariant = Color(0xFF334155),
    surfaceContainer = Color(0xFF1E293B),
    surfaceContainerHigh = Color(0xFF273549),
)

internal val LightShopColors = LightColors
internal val DarkShopColors = DarkColors
