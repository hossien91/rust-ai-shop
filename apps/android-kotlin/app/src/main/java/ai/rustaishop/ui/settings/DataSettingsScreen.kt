package ai.rustaishop.ui.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted

/**
 * Frame E of `design/screens/05-settings-full.html`: data and privacy.
 *
 * The four kv rows state what is actually true rather than what the mockup
 * prints: storage is the host's JSON key/value file because the
 * `storage-sqlite` sidecar is not shipped in the APK, no log retention is
 * configured so nothing is ever dropped, and there is no audit trail to
 * export. "پشتیبان ابری خاموش" is the one row that matches the design
 * exactly — nothing leaves the device.
 *
 * Both buttons are disabled with the reason printed: neither an audit
 * export nor a log purge has a route.
 */
@Composable
fun DataSettingsScreen(onBack: () -> Unit, modifier: Modifier = Modifier) {
    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        SectionRow(title = "ذخیره‌سازی و نگه‌داری", modifier = Modifier.padding(top = 6.dp))
        KvRow(label = "ذخیره‌سازی", value = "فایل KV محلی")
        KvRow(label = "نگه‌داری لاگ‌ها", value = "بدون محدودیت")
        KvRow(label = "خروجی audit", value = "پیاده‌سازی نشده")
        PillKvRow(
            label = "پشتیبان‌گیری ابری",
            badge = "خاموش",
        )

        Text(
            "storage-sqlite یک sidecar است و داخل APK بارگذاری نمی‌شود؛ پس ذخیره‌سازی فایلی host است.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 8.dp),
        )

        OutlinedButton(
            onClick = {},
            enabled = false,
            modifier = Modifier.fillMaxWidth().padding(top = 14.dp),
            shape = RoundedCornerShape(12.dp),
            border = BorderStroke(1.5.dp, ShopLine),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopMuted),
        ) {
            Text("خروجی audit (JSON/CSV)", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
        }

        OutlinedButton(
            onClick = {},
            enabled = false,
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            shape = RoundedCornerShape(12.dp),
            border = BorderStroke(1.5.dp, ShopLine),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopMuted),
        ) {
            Text("پاک‌کردن لاگ‌های قدیمی", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
        }
        Text(
            "logs.read فقط می‌خواند؛ نه خروجی audit دارد و نه پاک‌سازی.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 6.dp),
        )

        Note(
            text = "پشتیبان ابری طبق طراحی خاموش است؛ داده فقط روی دستگاه می‌ماند.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }
}

/** A `.kv` row whose value is a pill instead of plain text. */
@Composable
private fun PillKvRow(label: String, badge: String) {
    androidx.compose.foundation.layout.Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = androidx.compose.ui.Alignment.CenterVertically,
    ) {
        Text(
            label,
            fontSize = 11.sp,
            color = ShopMuted,
            modifier = Modifier.weight(1f),
        )
        PillBadge(text = badge, tone = PillTone.Off)
    }
}
