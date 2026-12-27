package ai.rustaishop.ui.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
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
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.PluginInfoDto
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark

/**
 * Frame C of `design/screens/04-settings-quick.html`: the plugins sub-page.
 *
 * What the host can actually verify is "loaded", so every row says exactly
 * that. The mockup also draws `started`/`failed` badges and install /
 * lifecycle-event buttons; those need `host::ops` and `host::installer`
 * exposed over HTTP, which they are not yet — the buttons are therefore
 * disabled with the reason printed instead of pretending to work.
 */
@Composable
fun PluginsScreen(
    client: ApiClient,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var plugins by remember { mutableStateOf<List<PluginInfoDto>>(emptyList()) }

    LaunchedEffect(Unit) {
        when (val result = client.plugins()) {
            is CallResult.Error -> {
                errorFa = result.messageFa
                loading = false
            }
            is CallResult.ApprovalRequired -> loading = false
            is CallResult.Ok -> {
                plugins = result.value.plugins
                loading = false
            }
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        SectionRow(
            title = "پلاگین‌های نصب‌شده",
            modifier = Modifier.padding(top = 4.dp),
        ) {
            Text(
                "${plugins.size} پلاگین",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                color = ShopPrimaryDark,
            )
        }

        when {
            loading -> Column(
                Modifier.fillMaxWidth().padding(vertical = 24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) { CircularProgressIndicator() }

            errorFa != null -> Text(
                errorFa.orEmpty(),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )

            plugins.isEmpty() -> Text(
                "افزونه‌ای بارگذاری نشده است.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 8.dp),
            )

            else -> Column(
                Modifier.padding(top = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                plugins.forEach { plugin -> PluginRow(plugin) }
            }
        }

        // Both controls below are real destinations in the design with no
        // route behind them yet. Disabled with the reason beats a button
        // that closes the page and changes nothing.
        PrimaryButton(
            text = "＋ نصب پلاگین (URL/پوشه)",
            modifier = Modifier.padding(top = 14.dp),
            enabled = false,
            onClick = {},
        )
        OutlinedButton(
            onClick = {},
            enabled = false,
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            shape = RoundedCornerShape(12.dp),
            border = BorderStroke(1.5.dp, ShopLine),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopMuted),
        ) {
            Text("رویدادهای چرخهٔ عمر", fontWeight = FontWeight.ExtraBold, fontSize = 12.sp)
        }
        Text(
            "این دو هنوز مسیر HTTP ندارند: نصب و فعال/غیرفعال از `host::installer` و `host::ops` می‌آیند که فعلاً فقط CLI هستند.",
            style = MaterialTheme.typography.labelSmall,
            color = ShopMuted,
            modifier = Modifier.padding(top = 6.dp),
        )

        Note(
            text = "امضای مانیفست و rollback در بک‌اند آماده‌اند؛ وقتی مسیر باز شود، فعال/غیرفعال بدون بیلد APK کار می‌کند.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }
}

/** One row of the plugin list (design C). */
@Composable
private fun PluginRow(plugin: PluginInfoDto) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surface, RoundedCornerShape(12.dp))
            .border(1.dp, ShopLine, RoundedCornerShape(12.dp))
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(emojiFor(plugin.id), fontSize = 18.sp, modifier = Modifier.padding(end = 10.dp))
        Column(Modifier.weight(1f)) {
            Text(
                plugin.id,
                fontSize = 11.5.sp,
                fontWeight = FontWeight.Bold,
                color = MaterialTheme.colorScheme.onSurface,
            )
            Text(
                buildString {
                    if (plugin.roles.isNotEmpty()) {
                        append("provides: ")
                        append(plugin.roles.joinToString(", "))
                        append(" · ")
                    }
                    append("${plugin.tools.size} ابزار")
                    if (plugin.tools.isEmpty()) append(" — بررسی شود")
                },
                fontSize = 10.sp,
                color = ShopMuted,
                modifier = Modifier.padding(top = 2.dp),
            )
        }
        PillBadge(text = "بارگذاری‌شده", tone = PillTone.Off)
    }
}

/** The icon each plugin's row wears in the mockup; a plug for the rest. */
private fun emojiFor(id: String): String = when (id) {
    "store-woo" -> "🛒"
    "zenproxy" -> "⚡"
    "agent" -> "🤖"
    "model-openai" -> "🤖"
    "tool-logs" -> "📋"
    "tool-system" -> "⚙️"
    else -> "🔌"
}
