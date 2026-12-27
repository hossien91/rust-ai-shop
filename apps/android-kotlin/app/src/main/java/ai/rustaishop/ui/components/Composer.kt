package ai.rustaishop.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.LockOpen
import androidx.compose.material.icons.filled.Send
import androidx.compose.material.icons.filled.SmartToy
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import ai.rustaishop.ui.theme.RustAiShopTheme
import ai.rustaishop.ui.theme.ShopChip
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopPrimary
import ai.rustaishop.ui.theme.ShopPrimaryDark
import ai.rustaishop.ui.theme.ShopCyan

/**
 * Composer per design 01-main.html:
 *  row1: text area
 *  row2: send (gradient) → model ghost (flex:1, shows name) → access ghost (36×32) → file ghost (36×32)
 *  row3: token chip + context chip, popovers open ABOVE the chips
 */
@Composable
fun Composer(
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    isStreaming: Boolean = false,
    modelName: String = "qwen4-35b",
    accessLabel: String = "کامل",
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
    models: List<String> = emptyList(),
    selectedModelId: String? = null,
    onSelectModel: (String) -> Unit = {},
) {
    var modelMenuOpen by remember { mutableStateOf(false) }
    var accessMenuOpen by remember { mutableStateOf(false) }
    var tokenPopoverOpen by remember { mutableStateOf(false) }
    var contextPopoverOpen by remember { mutableStateOf(false) }

    Surface(color = MaterialTheme.colorScheme.surface, modifier = modifier.fillMaxWidth()) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 10.dp)) {
            // Text area
            OutlinedTextField(
                value = value,
                onValueChange = onValueChange,
                modifier = Modifier.fillMaxWidth().border(1.5.dp, ShopLine, RoundedCornerShape(14.dp)),
                placeholder = { Text(placeholder) },
                shape = RoundedCornerShape(14.dp),
                maxLines = 4,
                leadingIcon = null,
            )

            // Row 2: send + model ghost + access ghost + file ghost
            Row(
                Modifier.fillMaxWidth().padding(top = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                // Send button — gradient blue (design .send)
                if (isStreaming) {
                    Box(
                        Modifier
                            .size(38.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(MaterialTheme.colorScheme.error)
                            .clickable { onStop() },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(Icons.Filled.Stop, contentDescription = "توقف", tint = Color.White, modifier = Modifier.size(18.dp))
                    }
                } else {
                    Box(
                        Modifier
                            .size(38.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(Brush.linearGradient(listOf(ShopPrimaryDark, Color(0xFF3B82F6), ShopCyan)))
                            .clickable(enabled = value.isNotBlank()) { onSend() },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(Icons.Filled.Send, contentDescription = "ارسال", tint = Color.White, modifier = Modifier.size(18.dp))
                    }
                }

                // Model ghost — takes remaining width (design .ghost-model flex:1)
                Box(
                    Modifier
                        .weight(1f)
                        .height(32.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .border(1.5.dp, ShopLine, RoundedCornerShape(10.dp))
                        .background(MaterialTheme.colorScheme.surface)
                        .clickable { modelMenuOpen = true }
                        .padding(horizontal = 8.dp),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text("🤖", style = MaterialTheme.typography.labelSmall)
                        Text(
                            modelName,
                            style = MaterialTheme.typography.labelSmall,
                            fontWeight = FontWeight.Bold,
                            color = MaterialTheme.colorScheme.onSurface,
                            maxLines = 1,
                        )
                        Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(14.dp))
                    }
                    // Model picker popover — opens ABOVE the button
                    DropdownMenu(
                        expanded = modelMenuOpen,
                        onDismissRequest = { modelMenuOpen = false },
                        modifier = Modifier.padding(bottom = 4.dp),
                    ) {
                        if (models.isEmpty()) {
                            DropdownMenuItem(
                                text = { Text("مدلی در دسترس نیست") },
                                onClick = { modelMenuOpen = false },
                            )
                        } else {
                            models.forEach { id ->
                                DropdownMenuItem(
                                    text = {
                                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                            Text("🤖")
                                            Text(id)
                                            if (id == selectedModelId) Text("فعلی", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.primary)
                                        }
                                    },
                                    onClick = { onSelectModel(id); modelMenuOpen = false },
                                )
                            }
                        }
                    }
                }

                // Access ghost — 36×32 fixed (design .ghost)
                Box(
                    Modifier
                        .width(36.dp)
                        .height(32.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .border(1.5.dp, ShopLine, RoundedCornerShape(10.dp))
                        .background(MaterialTheme.colorScheme.surface)
                        .clickable { accessMenuOpen = true },
                    contentAlignment = Alignment.Center,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text("🔓", style = MaterialTheme.typography.labelSmall)
                        Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(12.dp))
                    }
                    // Access popover — opens ABOVE
                    DropdownMenu(
                        expanded = accessMenuOpen,
                        onDismissRequest = { accessMenuOpen = false },
                        modifier = Modifier.padding(bottom = 4.dp),
                    ) {
                        listOf(
                            "دسترسی کامل" to "همهٔ ابزارها",
                            "فقط‌خواندنی" to "بدون نوشتن",
                            "بپرس" to "تأیید هر عملیات",
                        ).forEach { (label, hint) ->
                            DropdownMenuItem(
                                text = { Text("$label · $hint") },
                                onClick = { accessMenuOpen = false; onAccessClick() },
                            )
                        }
                    }
                }

                // File ghost — 36×32 fixed
                Box(
                    Modifier
                        .width(36.dp)
                        .height(32.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .border(1.5.dp, ShopLine, RoundedCornerShape(10.dp))
                        .background(MaterialTheme.colorScheme.surface)
                        .clickable { onAttachClick() },
                    contentAlignment = Alignment.Center,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text("📎", style = MaterialTheme.typography.labelSmall)
                        Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(12.dp))
                    }
                }
            }

            // Row 3: token + context chips (popovers open above)
            if (!tokenLabel.isNullOrBlank() || !contextLabel.isNullOrBlank()) {
                Row(
                    Modifier.fillMaxWidth().padding(top = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (!tokenLabel.isNullOrBlank()) {
                        Box(
                            Modifier
                                .weight(1f)
                                .height(30.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .border(1.dp, ShopLine, RoundedCornerShape(10.dp))
                                .background(Color(0xFFF6F9FF))
                                .clickable { tokenPopoverOpen = true }
                                .padding(horizontal = 8.dp),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Text("⚡", style = MaterialTheme.typography.labelSmall)
                                Text("توکن $tokenLabel", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurface)
                                Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(12.dp))
                            }
                            // Token popover — opens ABOVE the chip (design .pop-up)
                            DropdownMenu(
                                expanded = tokenPopoverOpen,
                                onDismissRequest = { tokenPopoverOpen = false },
                                modifier = Modifier.padding(bottom = 4.dp),
                            ) {
                                Column(Modifier.padding(8.dp)) {
                                    Text("⚡ مصرف توکن", fontWeight = FontWeight.Bold, style = MaterialTheme.typography.labelMedium)
                                    TokenRow("Cache hit", "78%")
                                    TokenRow("Uncached input", "2,179,542 tok")
                                    TokenRow("Cached input", "7,949,044 tok")
                                    TokenRow("Output", "33,635 tok")
                                }
                            }
                        }
                    }
                    if (!contextLabel.isNullOrBlank()) {
                        Box(
                            Modifier
                                .weight(1f)
                                .height(30.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .border(1.dp, ShopLine, RoundedCornerShape(10.dp))
                                .background(Color(0xFFF6F9FF))
                                .clickable { contextPopoverOpen = true }
                                .padding(horizontal = 8.dp),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Text("🧠", style = MaterialTheme.typography.labelSmall)
                                Text("کانتکس $contextLabel", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurface)
                                Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(12.dp))
                            }
                            // Context popover — opens ABOVE
                            DropdownMenu(
                                expanded = contextPopoverOpen,
                                onDismissRequest = { contextPopoverOpen = false },
                                modifier = Modifier.padding(bottom = 4.dp),
                            ) {
                                Column(Modifier.padding(8.dp)) {
                                    Text("🧠 پنجرهٔ کانتکس", fontWeight = FontWeight.Bold, style = MaterialTheme.typography.labelMedium)
                                    TokenRow("System prompt", "~2.2K")
                                    TokenRow("Tool definitions", "~133K")
                                    TokenRow("Messages", "~70K")
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun TokenRow(label: String, value: String) {
    Row(
        Modifier.fillMaxWidth().padding(vertical = 2.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(label, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(value, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold)
    }
}

@Preview(name = "Composer light", showBackground = true, widthDp = 390)
@Composable
private fun ComposerLightPreview() {
    RustAiShopTheme(darkTheme = false) {
        Composer(
            value = "سفارش‌ها رو نشون بده",
            onValueChange = {},
            modelName = "qwen4-35b",
            tokenLabel = "10.1M",
            contextLabel = "24%",
            models = listOf("qwen4-35b", "gpt-4o-mini"),
            selectedModelId = "qwen4-35b",
        )
    }
}

@Preview(name = "Composer dark streaming", showBackground = true, widthDp = 390)
@Composable
private fun ComposerDarkPreview() {
    RustAiShopTheme(darkTheme = true) {
        Composer(
            value = "",
            onValueChange = {},
            isStreaming = true,
            modelName = "qwen4-35b",
            tokenLabel = "10.1M",
            contextLabel = "24%",
        )
    }
}