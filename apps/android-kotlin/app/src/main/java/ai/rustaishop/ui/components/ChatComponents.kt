package ai.rustaishop.ui.components

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.shape.CircleShape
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
import androidx.compose.runtime.getValue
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
        topStart = 12.dp, topEnd = 12.dp,
        bottomStart = if (isUser) 4.dp else 12.dp,
        bottomEnd = if (isUser) 12.dp else 4.dp,
    )
    Column(modifier = modifier.fillMaxWidth(), horizontalAlignment = align) {
        Surface(shape = shape, color = bg, modifier = Modifier.widthIn(max = 320.dp)) {
            Text(
                text,
                color = fg,
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
            )
        }
        // Copy button OUTSIDE the bubble: tiny icon-only row underneath.
        if (onCopyClick != null) {
            IconButton(
                onClick = onCopyClick,
                modifier = Modifier.size(20.dp).padding(top = 1.dp),
            ) {
                Icon(
                    Icons.Filled.ContentCopy,
                    contentDescription = "کپی",
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(11.dp),
                )
            }
        }
    }
}

/**
 * "در حال فکر کردن…" indicator: three bouncing dots + label (design
 * 01-main .thinking/.tdots). Shown while the assistant bubble streams.
 */
@Composable
fun ThinkingIndicator(modifier: Modifier = Modifier) {
    val transition = rememberInfiniteTransition(label = "thinking")
    Row(
        modifier = modifier.padding(top = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(3.dp)) {
            repeat(3) { i ->
                val bounce by transition.animateFloat(
                    initialValue = 0f,
                    targetValue = -4f,
                    animationSpec = infiniteRepeatable(
                        animation = tween(600, delayMillis = i * 150, easing = LinearEasing),
                        repeatMode = RepeatMode.Reverse,
                    ),
                    label = "dot$i",
                )
                Box(
                    Modifier
                        .size(6.dp)
                        .offset(y = bounce.dp)
                        .clip(CircleShape)
                        .background(ShopPrimary),
                )
            }
        }
        Text("در حال فکر کردن…", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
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
