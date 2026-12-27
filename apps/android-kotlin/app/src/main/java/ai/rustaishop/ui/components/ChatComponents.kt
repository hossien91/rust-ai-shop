package ai.rustaishop.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Handyman
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import ai.rustaishop.ui.theme.RustAiShopTheme
import ai.rustaishop.ui.theme.ShopAmber
import ai.rustaishop.ui.theme.ShopAmberBg
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopPrimary

@Composable
fun MessageBubble(
    text: String,
    isUser: Boolean,
    modifier: Modifier = Modifier,
    onCopyClick: (() -> Unit)? = null,
) {
    val bg = if (isUser) ShopPrimary else MaterialTheme.colorScheme.surfaceVariant
    val fg = if (isUser) Color.White else MaterialTheme.colorScheme.onSurface
    val align = if (isUser) Alignment.Start else Alignment.End
    val shape = RoundedCornerShape(
        topStart = 14.dp, topEnd = 14.dp,
        bottomStart = if (isUser) 4.dp else 14.dp,
        bottomEnd = if (isUser) 14.dp else 4.dp,
    )
    // Box wraps the bubble and places the copy button OUTSIDE it (floating
    // at the top corner) so the button never adds padding/height to the
    // bubble itself — matches design 01-main .copybtn{position:absolute}.
    Box(modifier = modifier.fillMaxWidth()) {
        Surface(
            shape = shape,
            color = bg,
            modifier = Modifier
                .align(if (isUser) Alignment.TopStart else Alignment.TopEnd)
                .widthIn(max = 320.dp),
        ) {
            Column(Modifier.padding(horizontal = 12.dp, vertical = 10.dp)) {
                Text(text, color = fg, style = MaterialTheme.typography.bodyMedium)
            }
        }
        if (onCopyClick != null) {
            IconButton(
                onClick = onCopyClick,
                modifier = Modifier
                    .align(if (isUser) Alignment.TopEnd else Alignment.TopStart)
                    .padding(top = 4.dp, start = 4.dp, end = 4.dp),
            ) {
                Icon(
                    Icons.Filled.ContentCopy,
                    contentDescription = "کپی",
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(14.dp),
                )
            }
        }
    }
}

@Composable
fun ToolStepChip(
    toolName: String,
    statusLabel: String? = null,
    isDone: Boolean = true,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(50),
        color = MaterialTheme.colorScheme.surface,
        border = androidx.compose.foundation.BorderStroke(1.dp, ShopLine),
    ) {
        Row(
            Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(Icons.Filled.Handyman, contentDescription = null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.padding(end = 6.dp))
            Text(toolName, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary, fontWeight = FontWeight.Bold)
            if (!statusLabel.isNullOrBlank()) {
                Text(" — $statusLabel ", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            if (isDone) Icon(Icons.Filled.Check, contentDescription = null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.padding(start = 2.dp))
        }
    }
}

@Composable
fun ApprovalCard(
    toolName: String,
    argumentSummary: String,
    argHash: String,
    modifier: Modifier = Modifier,
    onApprove: () -> Unit = {},
    onReject: () -> Unit = {},
) {
    Card(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(containerColor = ShopAmberBg),
        border = androidx.compose.foundation.BorderStroke(1.5.dp, ShopAmber),
    ) {
        Column(Modifier.padding(12.dp)) {
            Text("✋ تأیید لازم است — $toolName", color = ShopAmber, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.ExtraBold)
            Text(argumentSummary, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurface, modifier = Modifier.padding(top = 4.dp))
            Text("هش: $argHash (ضدتغییر)", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(top = 2.dp))
            Row(Modifier.padding(top = 8.dp)) {
                Button(onClick = onApprove, shape = RoundedCornerShape(50), colors = ButtonDefaults.buttonColors(containerColor = ShopPrimary)) {
                    Text("تأیید")
                }
                OutlinedButton(onClick = onReject, shape = RoundedCornerShape(50), modifier = Modifier.padding(start = 8.dp)) {
                    Text("رد", color = MaterialTheme.colorScheme.onSurface)
                }
            }
        }
    }
}

@Preview(name = "ChatComponents light", showBackground = true, widthDp = 390)
@Composable
private fun ChatComponentsLightPreview() {
    RustAiShopTheme(darkTheme = false) {
        Column(Modifier.padding(12.dp)) {
            MessageBubble("سفارش‌های امروز رو نشون بده", isUser = true, onCopyClick = {})
            MessageBubble("امروز ۳ سفارش داری", isUser = false, onCopyClick = {})
            ToolStepChip("store.orders.list", "اجرا شد", isDone = true)
            ApprovalCard("store.orders.update_status", "سفارش #1042 ← وضعیت «تکمیل‌شده»", "9f3a…c21d")
        }
    }
}

@Preview(name = "ChatComponents dark", showBackground = true, widthDp = 390)
@Composable
private fun ChatComponentsDarkPreview() {
    RustAiShopTheme(darkTheme = true) {
        Column(Modifier.padding(12.dp)) {
            MessageBubble("سفارش‌های امروز رو نشون بده", isUser = true, onCopyClick = {})
            MessageBubble("امروز ۳ سفارش داری", isUser = false, onCopyClick = {})
            ToolStepChip("store.orders.list", "اجرا شد", isDone = true)
            ApprovalCard("store.orders.update_status", "سفارش #1042 ← وضعیت «تکمیل‌شده»", "9f3a…c21d")
        }
    }
}
