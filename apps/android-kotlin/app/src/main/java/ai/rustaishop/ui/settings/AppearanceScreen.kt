package ai.rustaishop.ui.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.AppearanceStore
import ai.rustaishop.core.TextSize
import ai.rustaishop.core.ThemeMode
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark

/**
 * Frame F of `design/screens/05-settings-full.html`: theme and text size.
 *
 * This is the one settings frame with no backend behind it — both values
 * live entirely in the shell — so it is complete rather than honest about a
 * missing route. Selections apply and persist the moment they are tapped,
 * and the preview below is the same text the rest of the app renders: a
 * save button that only re-wrote what was already written would be the
 * dead control this settings work exists to remove.
 */
@Composable
fun AppearanceScreen(
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        SectionRow(title = "تم", modifier = Modifier.padding(top = 6.dp))
        Seg(
            options = listOf("روشن", "تیره", "سیستم"),
            selectedIndex = AppearanceStore.themeMode.ordinal,
            onSelect = { index ->
                ThemeMode.entries.getOrNull(index)?.let { mode ->
                    AppearanceStore.setThemeMode(context, mode)
                }
            },
            modifier = Modifier.padding(top = 6.dp),
        )

        SectionRow(title = "اندازهٔ متن", modifier = Modifier.padding(top = 16.dp))
        Seg(
            options = listOf("کوچک", "متوسط", "بزرگ"),
            selectedIndex = AppearanceStore.textSize.ordinal,
            onSelect = { index ->
                TextSize.entries.getOrNull(index)?.let { size ->
                    AppearanceStore.setTextSize(context, size)
                }
            },
            modifier = Modifier.padding(top = 6.dp),
        )

        // `.preview`: the same sentence the shop uses, rendered at the
        // chosen size so the effect is visible before leaving the page.
        Surface(
            modifier = Modifier.fillMaxWidth().padding(top = 14.dp),
            shape = RoundedCornerShape(12.dp),
            color = MaterialTheme.colorScheme.surfaceContainerHigh,
            border = BorderStroke(1.dp, ShopLine),
        ) {
            Text(
                "پیش‌نمایش: سفارش #1044 — ۶۸۰٬۰۰۰ تومان — در حال رسیدگی",
                fontSize = 12.5.sp * AppearanceStore.textSize.scale,
                lineHeight = 24.sp,
                color = MaterialTheme.colorScheme.onSurface,
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            )
        }

        FixedRow(label = "فونت", value = "وزیرمتن")
        FixedRow(label = "جهت رابط", value = "راست‌به‌چپ")

        Note(
            text = "تغییرات بلافاصله اعمال و ذخیره می‌شوند؛ فونت و جهت رابط ثابت‌اند و تغییر نمی‌کنند.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }
}

/** A `.kv` row whose value carries a «ثابت» pill. */
@Composable
private fun FixedRow(label: String, value: String) {
    Row(
        modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            label,
            fontSize = 11.sp,
            color = ShopMuted,
            modifier = Modifier.weight(1f),
        )
        Text(
            value,
            fontSize = 11.sp,
            fontWeight = FontWeight.Bold,
            color = MaterialTheme.colorScheme.onSurface,
        )
        Spacer(Modifier.width(6.dp))
        PillBadge(text = "ثابت", tone = PillTone.On)
    }
}
