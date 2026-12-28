package ai.rustaishop.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Chat
import androidx.compose.material.icons.filled.Inventory2
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.ShoppingCart
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import ai.rustaishop.ui.theme.RustAiShopTheme
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopSuccess
import ai.rustaishop.ui.theme.ShopSuccessBg
import ai.rustaishop.ui.theme.ShopWarning
import ai.rustaishop.ui.theme.ShopWarningBg
import ai.rustaishop.ui.theme.ShopRed
import ai.rustaishop.ui.theme.ShopRedBg

enum class StatusTone { Success, Warning, Error, Neutral }

@Composable
fun StatusBadge(label: String, tone: StatusTone, modifier: Modifier = Modifier) {
    val (bg, fg) = when (tone) {
        StatusTone.Success -> ShopSuccessBg to ShopSuccess
        StatusTone.Warning -> ShopWarningBg to ShopWarning
        StatusTone.Error -> ShopRedBg to ShopRed
        StatusTone.Neutral -> ShopChip to ShopPrimary
    }
    Surface(shape = RoundedCornerShape(50), color = bg, modifier = modifier) {
        Text(label, color = fg, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold, modifier = Modifier.padding(horizontal = 8.dp, vertical = 2.dp))
    }
}

@Composable
fun KpiCard(
    label: String,
    value: String,
    deltaLabel: String? = null,
    deltaTone: StatusTone = StatusTone.Success,
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)? = null,
) {
    val m = if (onClick != null) modifier.clickable { onClick() } else modifier
    Card(
        modifier = m,
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        Column(Modifier.padding(10.dp)) {
            Text(label, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Text(value, style = MaterialTheme.typography.titleMedium, color = ShopPrimary, fontWeight = FontWeight.ExtraBold, modifier = Modifier.padding(vertical = 2.dp))
            if (!deltaLabel.isNullOrBlank()) {
                val c = when (deltaTone) {
                    StatusTone.Success -> ShopSuccess
                    StatusTone.Warning -> ShopWarning
                    StatusTone.Error -> ShopRed
                    else -> MaterialTheme.colorScheme.onSurfaceVariant
                }
                Text(deltaLabel, style = MaterialTheme.typography.labelSmall, color = c)
            }
        }
    }
}

@Composable
fun ProductRow(
    name: String,
    sku: String,
    stockLabel: String,
    priceLabel: String,
    amountLabel: String? = null,
    thumbIcon: ImageVector = Icons.Filled.Inventory2,
    stockTone: StatusTone? = null,
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)? = null,
) {
    val m = if (onClick != null) modifier.clickable { onClick() } else modifier
    Card(
        modifier = m.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        Row(Modifier.padding(horizontal = 10.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Box(
                modifier = Modifier.size(36.dp).background(ShopChip, RoundedCornerShape(10.dp)),
                contentAlignment = Alignment.Center,
            ) {
                Icon(thumbIcon, contentDescription = null, tint = ShopPrimary)
            }
            Column(Modifier.weight(1f).padding(start = 10.dp)) {
                Text(name, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                // Stock is intentionally not shown here (shop tab design):
                // the row carries the SKU alone when no label is given.
                val meta = if (stockLabel.isBlank()) sku else "$sku · $stockLabel"
                Text(meta, style = MaterialTheme.typography.bodySmall, color = if (stockTone == StatusTone.Warning) ShopWarning else if (stockTone == StatusTone.Error) ShopRed else MaterialTheme.colorScheme.onSurfaceVariant, fontWeight = if (stockTone != null && stockTone != StatusTone.Neutral) FontWeight.Bold else FontWeight.Normal)
            }
            Column(horizontalAlignment = Alignment.End) {
                Text(amountLabel ?: priceLabel, style = MaterialTheme.typography.bodySmall, fontWeight = FontWeight.ExtraBold, color = ShopPrimary)
                if (stockTone == StatusTone.Error) StatusBadge("ناموجود", StatusTone.Error)
            }
        }
    }
}

@Composable
fun OrderRow(
    orderLabel: String,
    customerLabel: String,
    timeLabel: String,
    amountLabel: String,
    statusLabel: String,
    statusTone: StatusTone,
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)? = null,
) {
    val m = if (onClick != null) modifier.clickable { onClick() } else modifier
    Card(
        modifier = m.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        Row(Modifier.padding(horizontal = 10.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Box(
                modifier = Modifier.size(36.dp).background(ShopChip, RoundedCornerShape(10.dp)),
                contentAlignment = Alignment.Center,
            ) {
                Icon(Icons.Filled.ShoppingCart, contentDescription = null, tint = ShopPrimary)
            }
            Column(Modifier.weight(1f).padding(start = 10.dp)) {
                Text(orderLabel, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
                Text("$customerLabel · $timeLabel", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Text(amountLabel, style = MaterialTheme.typography.bodySmall, fontWeight = FontWeight.ExtraBold, color = ShopPrimary, modifier = Modifier.padding(end = 8.dp))
            StatusBadge(statusLabel, statusTone)
        }
    }
}

enum class PluginState(val label: String, val tone: StatusTone) {
    Started("started", StatusTone.Success),
    Loaded("loaded", StatusTone.Neutral),
    Stopped("شناسایی‌نشده", StatusTone.Warning),
    Failed("failed", StatusTone.Error),
    NotInstalled("نصب‌نشده", StatusTone.Neutral),
}

@Composable
fun PluginRow(
    name: String,
    detail: String,
    state: PluginState,
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)? = null,
) {
    val m = if (onClick != null) modifier.clickable { onClick() } else modifier
    val dot = when (state) {
        PluginState.Started -> ShopSuccess
        PluginState.Loaded -> ShopPrimary
        PluginState.Stopped -> Color(0xFFE0A400)
        PluginState.Failed -> ShopRed
        PluginState.NotInstalled -> Color(0xFF9AA39B)
    }
    Card(
        modifier = m.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.size(9.dp).background(dot, CircleShape))
            Text(name, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold, modifier = Modifier.padding(start = 10.dp))
            Text("${state.label} · $detail", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f).padding(start = 8.dp), textAlign = TextAlign.Start)
        }
    }
}

@Composable
fun SessionRow(
    title: String,
    subtitle: String,
    isActive: Boolean = false,
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)? = null,
) {
    val m = if (onClick != null) modifier.clickable { onClick() } else modifier
    Card(
        modifier = m.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.size(9.dp).background(if (isActive) ShopSuccess else Color(0xFF9AA39B), CircleShape))
            Column(Modifier.weight(1f).padding(start = 10.dp)) {
                Text(title, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold)
                Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Icon(Icons.Filled.Chat, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

@Composable
fun SettingsField(
    label: String,
    value: String,
    modifier: Modifier = Modifier,
    isSecret: Boolean = false,
    trailingLabel: String? = null,
    onClick: (() -> Unit)? = null,
) {
    val m = if (onClick != null) modifier.clickable { onClick() } else modifier
    Card(
        modifier = m.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = androidx.compose.foundation.BorderStroke(1.5.dp, ShopLine),
    ) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 9.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(label, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(value, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Bold, modifier = Modifier.padding(top = 2.dp))
            }
            if (isSecret) {
                Surface(shape = RoundedCornerShape(50), color = ShopChip) {
                    Row(Modifier.padding(horizontal = 8.dp, vertical = 2.dp), verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Filled.Lock, contentDescription = "Keystore", tint = ShopPrimary, modifier = Modifier.size(12.dp))
                        Text("Keystore", style = MaterialTheme.typography.labelSmall, color = ShopPrimaryDarkColor(), modifier = Modifier.padding(start = 4.dp))
                    }
                }
            } else if (!trailingLabel.isNullOrBlank()) {
                Text(trailingLabel, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun ShopPrimaryDarkColor(): Color = ShopPrimary

@Preview(name = "ShopComponents light", showBackground = true, widthDp = 390)
@Composable
private fun ShopLightPreview() {
    RustAiShopTheme(darkTheme = false) {
        Column(Modifier.padding(12.dp)) {
            KpiCard("فروش امروز", "۱۲٬۴۳۰٬۰۰۰ تومان", "▲ ۸٪ نسبت به دیروز")
            ProductRow("قهوهٔ عربیکا ۲۵۰ گرم", "SKU-1024", "موجودی: ۳۲ عدد", "۳۸۵٬۰۰۰")
            OrderRow("#1044 — سارا محمدی", "سارا محمدی", "امروز ۱۰:۲۴", "۶۸۰٬۰۰۰ تومان", "در حال رسیدگی", StatusTone.Neutral)
            PluginRow("store-woo", "v0.1", PluginState.Started)
            SessionRow("گفتگوی امروز — فروشگاه", "۱۲ دقیقه پیش · مدل qwen", isActive = true)
            SettingsField("Consumer Key / Secret", "••••••••••••", isSecret = true)
        }
    }
}

@Preview(name = "ShopComponents dark", showBackground = true, widthDp = 390)
@Composable
private fun ShopDarkPreview() {
    RustAiShopTheme(darkTheme = true) {
        Column(Modifier.padding(12.dp)) {
            KpiCard("فروش امروز", "۱۲٬۴۳۰٬۰۰۰ تومان", "▲ ۸٪ نسبت به دیروز")
            ProductRow("چای سبز ارگانیک", "SKU-1031", "موجودی کم: ۴ عدد", "۲۱۰٬۰۰۰", stockTone = StatusTone.Warning)
            OrderRow("#1045 — نرگس احمدی", "نرگس احمدی", "امروز ۱۱:۰۲", "۲۹۵٬۰۰۰ تومان", "در انتظار", StatusTone.Warning)
            PluginRow("mcp", "v0.1", PluginState.Stopped)
            SessionRow("موجودی هفتهٔ گذشته", "دیروز · مدل qwen", isActive = false)
            SettingsField("API Key", "sk-••••••••", isSecret = true)
        }
    }
}
