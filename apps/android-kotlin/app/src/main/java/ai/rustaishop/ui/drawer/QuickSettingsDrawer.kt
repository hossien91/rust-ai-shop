package ai.rustaishop.ui.drawer

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import ai.rustaishop.ui.theme.RustAiShopTheme
import ai.rustaishop.ui.theme.ShopCyan
import ai.rustaishop.ui.theme.ShopPrimaryDark

/** Destination of a quick-settings row (design 01-main F, 04-settings-quick). */
enum class QuickSetting {
    Providers,
    Plugins,
    Skills,
    Logs,
    Mcp,
    Full,
}

/**
 * Hamburger drawer: **quick settings** (design 01-main F / 04-settings-quick A).
 *
 * Left-side panel (its LTR drawer anchors "start" to the left edge,
 * where the hamburger button sits) with the harness title, one row per
 * quick destination and
 * the full-settings button pinned to the bottom. Every row carries a live
 * subtitle so the drawer answers "what is configured?" without opening a page.
 */
@Composable
fun QuickSettingsDrawer(
    onOpen: (QuickSetting) -> Unit,
    onClose: () -> Unit,
    providerSummary: String,
    pluginSummary: String,
    skillSummary: String,
    logSummary: String,
    mcpSummary: String,
    modifier: Modifier = Modifier,
) {
    // Opaque surface background: the panel must read as a solid sheet,
    // not a transparent overlay over the content behind it.
    Column(modifier.fillMaxSize().background(MaterialTheme.colorScheme.surface)) {
        // Gradient header with the app title and a close affordance.
        Row(
            modifier = modifier
                .fillMaxWidth()
                .background(Brush.horizontalGradient(listOf(ShopPrimaryDark, Color(0xFF3B82F6), ShopCyan)))
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                "🌀 هارنس فروشگاه",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.ExtraBold,
                color = Color.White,
                modifier = Modifier.weight(1f),
            )
            IconButton(onClick = onClose, modifier = Modifier.size(28.dp).clip(RoundedCornerShape(9.dp)).background(Color.White.copy(alpha = 0.16f))) {
                Icon(Icons.Filled.Close, contentDescription = "بستن", tint = Color.White, modifier = Modifier.size(16.dp))
            }
        }

        Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
            Text(
                "تنظیمات سریع",
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.ExtraBold,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 4.dp),
            )
            QuickRow("🤖", "ارائه‌دهندگان", providerSummary) { onOpen(QuickSetting.Providers) }
            QuickRow("🔌", "پلاگین‌ها", pluginSummary) { onOpen(QuickSetting.Plugins) }
            QuickRow("⚡", "اسکیل‌ها", skillSummary) { onOpen(QuickSetting.Skills) }
            QuickRow("📜", "لاگ‌ها", logSummary) { onOpen(QuickSetting.Logs) }
            QuickRow("🔌", "MCP", mcpSummary) { onOpen(QuickSetting.Mcp) }

            // Full settings pinned to the bottom of the drawer.
            Surface(
                color = MaterialTheme.colorScheme.surface,
                modifier = Modifier.fillMaxWidth().padding(12.dp),
            ) {
                Box(
                    Modifier.fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(MaterialTheme.colorScheme.primaryContainer)
                        .clickable { onOpen(QuickSetting.Full) }
                        .padding(vertical = 10.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        "⚙️ تنظیمات",
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.ExtraBold,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
            }
        }
    }
}

/** One quick-settings row: emoji tile, title, subtitle and a chevron. */
@Composable
private fun QuickRow(emoji: String, title: String, subtitle: String, onClick: () -> Unit) {
    Row(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 16.dp, vertical = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(
            Modifier.size(26.dp).clip(RoundedCornerShape(8.dp)).background(MaterialTheme.colorScheme.surfaceContainerHighest),
            contentAlignment = Alignment.Center,
        ) {
            Text(emoji, style = MaterialTheme.typography.labelMedium)
        }
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
            Text(subtitle, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Icon(Icons.AutoMirrored.Filled.KeyboardArrowLeft, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Preview(name = "Quick settings light", showBackground = true, widthDp = 390)
@Composable
private fun QuickSettingsLightPreview() {
    RustAiShopTheme(darkTheme = false) {
        QuickSettingsDrawer(
            onOpen = {}, onClose = {},
            providerSummary = "۲ provider · qwen4-35b فعال",
            pluginSummary = "۹ پلاگین · ۶ فعال",
            skillSummary = "۴ اسکیل نصب‌شده",
            logSummary = "رخدادهای هارنس و پلاگین‌ها",
            mcpSummary = "سرورها و ابزارهای خارجی",
        )
    }
}

@Preview(name = "Quick settings dark", showBackground = true, widthDp = 390)
@Composable
private fun QuickSettingsDarkPreview() {
    RustAiShopTheme(darkTheme = true) {
        QuickSettingsDrawer(
            onOpen = {}, onClose = {},
            providerSummary = "۲ provider · qwen4-35b فعال",
            pluginSummary = "۹ پلاگین · ۶ فعال",
            skillSummary = "۴ اسکیل نصب‌شده",
            logSummary = "رخدادهای هارنس و پلاگین‌ها",
            mcpSummary = "سرورها و ابزارهای خارجی",
        )
    }
}
