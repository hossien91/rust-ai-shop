package ai.rustaishop.ui.settings

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.AppearanceStore
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.ThemeMode
import ai.rustaishop.core.TextSize
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted

/**
 * Frame A of `design/screens/05-settings-full.html`: the settings home that
 * the drawer's dead `⚙️ تنظیمات` button now opens.
 *
 * Two of the five rows carry live data (the provider row reads
 * `GET /providers`, the appearance row reads [AppearanceStore]); the rest
 * describe what their section holds rather than claiming a state no route
 * reports. Tapping a section that is not built yet says so instead of
 * closing on nothing — the failure the original button was reported for.
 */
@Composable
fun SettingsHomeScreen(
    client: ApiClient,
    onBack: () -> Unit,
    onOpenStoreSettings: () -> Unit,
    onOpenStoreProducts: () -> Unit,
    onOpenInventory: () -> Unit,
    onOpenStoreOrders: () -> Unit,
    onOpenStoreReports: () -> Unit,
    onOpenAgentSettings: () -> Unit,
    onOpenDataSettings: () -> Unit,
    onOpenProviderSettings: () -> Unit,
    onOpenAppearance: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var query by remember { mutableStateOf("") }
    var providerSummary by remember { mutableStateOf("در حال خواندن…") }
    var pluginCount by remember { mutableStateOf<Int?>(null) }

    LaunchedEffect(Unit) {
        when (val result = client.providers()) {
            is CallResult.Ok -> {
                val ids = result.value.roles["model"].orEmpty()
                val active = result.value.selection["model"] ?: ids.firstOrNull()
                providerSummary = when {
                    ids.isEmpty() -> "افزونه‌ای با نقش model نیست"
                    else -> "${ids.size} provider · ${active} فعال"
                }
            }
            is CallResult.Error -> providerSummary = "خواندن فهرست ناموفق بود"
            is CallResult.ApprovalRequired -> Unit
        }
        when (val result = client.plugins()) {
            is CallResult.Ok -> pluginCount = result.value.plugins.size
            else -> Unit
        }
    }

    val appearanceSummary = buildString {
        append(
            when (AppearanceStore.themeMode) {
                ThemeMode.Light -> "روشن"
                ThemeMode.Dark -> "تیره"
                ThemeMode.System -> "سیستم"
            },
        )
        append(" · متن ")
        append(
            when (AppearanceStore.textSize) {
                TextSize.Small -> "کوچک"
                TextSize.Medium -> "متوسط"
                TextSize.Large -> "بزرگ"
            },
        )
        append(" · وزیرمتن")
    }

    val rows = listOf(
        SettingRowUi("🛒", "فروشگاه", "آدرس ووکامرس · کلیدها فقط در Keystore", onClick = onOpenStoreSettings),
        SettingRowUi("📦", "محصولات", "لیست، جستجو و مدیریت محصولات", onClick = onOpenStoreProducts),
        SettingRowUi("🏬", "انبار", "موجودی، قیمت و وضعیت کالاها", onClick = onOpenInventory),
        SettingRowUi("🧾", "سفارشات", "لیست سفارشات و تغییر وضعیت", onClick = onOpenStoreOrders),
        SettingRowUi("📊", "گزارشات", "KPIها، فروش و آمار فروشگاه", onClick = onOpenStoreReports),
        SettingRowUi("🤖", "Provider مدل", providerSummary, onClick = onOpenProviderSettings),
        SettingRowUi(
            "🧠",
            "رفتار ایجنت",
            "دسترسی، سیاست تأیید و حافظهٔ نشست",
            onClick = onOpenAgentSettings,
        ),
        SettingRowUi(
            "🗄️",
            "داده و حریم خصوصی",
            "ذخیره‌سازی، نگه‌داری لاگ و پشتیبان",
            onClick = onOpenDataSettings,
        ),
        SettingRowUi("🎨", "ظاهر", appearanceSummary, onClick = onOpenAppearance),
    )

    val visible = rows.filter {
        query.isBlank() || it.title.contains(query) || it.subtitle.contains(query)
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        OutlinedTextField(
            value = query,
            onValueChange = { query = it },
            placeholder = { Text("🔍 جستجو در تنظیمات…") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            shape = RoundedCornerShape(14.dp),
        )

        Column(
            Modifier.padding(top = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            visible.forEach { row -> SettingRow(row) }
        }

        if (visible.isEmpty()) {
            Text(
                "چیزی با این جستجو پیدا نشد.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 12.dp),
            )
        }

        SectionRow(title = "دربارهٔ هارنس", modifier = Modifier.padding(top = 18.dp))
        KvRow(
            label = "افزونه‌های بارگذاری‌شده",
            value = pluginCount?.let { "$it پلاگین" } ?: "—",
        )
        KvRow(label = "فونت", value = "وزیرمتن")
        KvRow(label = "جهت رابط", value = "راست‌به‌چپ")
    }
}

/** One entry of the settings home. */
private data class SettingRowUi(
    val emoji: String,
    val title: String,
    val subtitle: String,
    val onClick: () -> Unit,
)

@Composable
private fun SettingRow(row: SettingRowUi) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surface, RoundedCornerShape(12.dp))
            .border(1.dp, ShopLine, RoundedCornerShape(12.dp))
            .clickable(onClick = row.onClick)
            .padding(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .size(34.dp)
                .background(ShopChip, RoundedCornerShape(10.dp)),
            contentAlignment = Alignment.Center,
        ) {
            Text(row.emoji, fontSize = 16.sp)
        }
        Column(Modifier.weight(1f).padding(horizontal = 10.dp)) {
            Text(
                row.title,
                fontSize = 12.sp,
                fontWeight = FontWeight.Bold,
                color = MaterialTheme.colorScheme.onSurface,
            )
            Text(
                row.subtitle,
                fontSize = 10.sp,
                color = ShopMuted,
                modifier = Modifier.padding(top = 2.dp),
            )
        }
        Text("‹", fontSize = 14.sp, color = ShopMuted)
    }
}

/** `.kv`: the label/value row used at the bottom of a settings page. */
@Composable
internal fun KvRow(label: String, value: String) {
    Row(
        modifier = Modifier.fillMaxWidth(),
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
    }
}
