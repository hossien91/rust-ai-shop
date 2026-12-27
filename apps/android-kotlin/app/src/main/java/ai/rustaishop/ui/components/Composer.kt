package ai.rustaishop.ui.components

import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.LockOpen
import androidx.compose.material.icons.filled.SmartToy
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import ai.rustaishop.ui.theme.RustAiShopTheme
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopPrimary

@Composable
fun Composer(
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    isStreaming: Boolean = false,
    modelName: String = "qwen4-35b",
    accessLabel: String = "دسترسی: کامل",
    tokenLabel: String? = null,
    contextLabel: String? = null,
    placeholder: String = "چه کاری انجام بشه؟ / دستور، @فایل…",
    onSend: () -> Unit = {},
    onStop: () -> Unit = {},
    onModelClick: () -> Unit = {},
    onAccessClick: () -> Unit = {},
    onAttachClick: () -> Unit = {},
    onTokenClick: (() -> Unit)? = null,
    onContextClick: (() -> Unit)? = null,
) {
    Surface(color = MaterialTheme.colorScheme.surface, modifier = modifier.fillMaxWidth()) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 10.dp)) {
            OutlinedTextField(
                value = value,
                onValueChange = onValueChange,
                modifier = Modifier.fillMaxWidth().border(1.5.dp, ShopLine, RoundedCornerShape(14.dp)),
                placeholder = { Text(placeholder) },
                shape = RoundedCornerShape(14.dp),
                maxLines = 4,
                leadingIcon = null,
            )
            Row(Modifier.fillMaxWidth().padding(top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                if (isStreaming) {
                    IconButton(onClick = onStop) {
                        Icon(Icons.Filled.Stop, contentDescription = "توقف", tint = MaterialTheme.colorScheme.error)
                    }
                    Text("در حال تولید…", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                } else {
                    IconButton(onClick = onSend, enabled = value.isNotBlank()) {
                        Icon(Icons.Filled.Send, contentDescription = "ارسال", tint = ShopPrimary)
                    }
                }
                TextButton(onClick = onModelClick, modifier = Modifier.weight(1f)) {
                    Icon(Icons.Filled.SmartToy, contentDescription = null, tint = MaterialTheme.colorScheme.onSurface)
                    Text(modelName, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurface, modifier = Modifier.padding(horizontal = 4.dp))
                    Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                IconButton(onClick = onAccessClick) {
                    Icon(Icons.Filled.LockOpen, contentDescription = "سطح دسترسی", tint = MaterialTheme.colorScheme.onSurface)
                }
                IconButton(onClick = onAttachClick) {
                    Icon(Icons.Filled.AttachFile, contentDescription = "پیوست فایل", tint = MaterialTheme.colorScheme.onSurface)
                }
            }
            if (!tokenLabel.isNullOrBlank() || !contextLabel.isNullOrBlank()) {
                Row(Modifier.fillMaxWidth().padding(top = 6.dp)) {
                    if (!tokenLabel.isNullOrBlank()) {
                        Surface(shape = RoundedCornerShape(10.dp), color = ShopChip, modifier = Modifier.weight(1f).padding(end = 4.dp)) {
                            TextButton(onClick = { onTokenClick?.invoke() }, enabled = onTokenClick != null, modifier = Modifier.fillMaxWidth()) {
                                Text("⚡ توکن $tokenLabel", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurface)
                            }
                        }
                    }
                    if (!contextLabel.isNullOrBlank()) {
                        Surface(shape = RoundedCornerShape(10.dp), color = ShopChip, modifier = Modifier.weight(1f).padding(start = 4.dp)) {
                            TextButton(onClick = { onContextClick?.invoke() }, enabled = onContextClick != null, modifier = Modifier.fillMaxWidth()) {
                                Text("🧠 کانتکس $contextLabel", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurface)
                            }
                        }
                    }
                }
            }
            Text(accessLabel, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(top = 4.dp))
        }
    }
}

@Preview(name = "Composer light", showBackground = true, widthDp = 390)
@Composable
private fun ComposerLightPreview() {
    RustAiShopTheme(darkTheme = false) {
        Composer(value = "سفارش‌ها رو نشون بده", onValueChange = {}, modelName = "qwen4-35b", tokenLabel = "10.1M", contextLabel = "24%")
    }
}

@Preview(name = "Composer dark streaming", showBackground = true, widthDp = 390)
@Composable
private fun ComposerDarkPreview() {
    RustAiShopTheme(darkTheme = true) {
        Composer(value = "", onValueChange = {}, isStreaming = true, modelName = "qwen4-35b", tokenLabel = "10.1M", contextLabel = "24%")
    }
}
