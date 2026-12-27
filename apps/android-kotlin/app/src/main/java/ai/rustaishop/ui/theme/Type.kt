package ai.rustaishop.ui.theme

import androidx.compose.material3.Typography
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import ai.rustaishop.R

/**
 * وزیرمتن — از res/font/vazirmatn_{regular,medium,bold,extrabold}.ttf
 * (فونت‌فمیلی: res/font/vazirmatn.xml)
 *
 * Wenn die TTF-Dateien fehlen, faellt [Vazirmatn] auf
 * [FontFamily.Default] zurueck (Systemfont). Siehe README.
 */
val Vazirmatn: FontFamily = try {
    FontFamily(
        Font(R.font.vazirmatn_regular, FontWeight.Normal),
        Font(R.font.vazirmatn_medium, FontWeight.Medium),
        Font(R.font.vazirmatn_bold, FontWeight.Bold),
        Font(R.font.vazirmatn_extrabold, FontWeight.ExtraBold),
    )
} catch (_: Exception) {
    FontFamily.Default
}

internal fun shopTypography(fontFamily: FontFamily = Vazirmatn): Typography {
    val base = Typography()
    return Typography(
        displayLarge = base.displayLarge.copy(fontFamily = fontFamily, fontWeight = FontWeight.ExtraBold),
        displayMedium = base.displayMedium.copy(fontFamily = fontFamily, fontWeight = FontWeight.ExtraBold),
        headlineLarge = base.headlineLarge.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
        headlineMedium = base.headlineMedium.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
        titleLarge = base.titleLarge.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
        titleMedium = base.titleMedium.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
        titleSmall = base.titleSmall.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
        bodyLarge = base.bodyLarge.copy(fontFamily = fontFamily, fontWeight = FontWeight.Normal, fontSize = 15.sp, lineHeight = 27.sp),
        bodyMedium = base.bodyMedium.copy(fontFamily = fontFamily, fontWeight = FontWeight.Normal, fontSize = 13.sp, lineHeight = 24.sp),
        bodySmall = base.bodySmall.copy(fontFamily = fontFamily, fontWeight = FontWeight.Normal, fontSize = 11.5.sp, lineHeight = 20.sp),
        labelLarge = base.labelLarge.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
        labelMedium = base.labelMedium.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
        labelSmall = base.labelSmall.copy(fontFamily = fontFamily, fontWeight = FontWeight.Bold),
    )
}

val ShopTypography: Typography = shopTypography()
