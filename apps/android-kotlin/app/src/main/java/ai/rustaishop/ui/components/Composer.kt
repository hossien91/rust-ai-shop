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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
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
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.UsageTotals
import ai.rustaishop.ui.theme.RustAiShopTheme
import ai.rustaishop.ui.theme.ShopCyan
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark

/**
 * Composer (design 01-main, revised):
 *  - Send button sits INSIDE the text field on the LEFT edge, with an
 *    auto-mirrored icon for RTL and the blue gradient.
 *  - Row 2: فایل | دسترسی | توکن | مدل. Every button's popover opens
 *    ABOVE the button itself. مدل is the wide flex button and keeps
 *    the model name. The دسترسی popover switches the host's access mode
 *    (`onSelectAccess`); the توکن popover renders the real [usage]
 *    counters (refreshed through `onTokenClick`) — no fabricated values.
 */
@Composable
fun Composer(
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    isStreaming: Boolean = false,
    modelName: String = "qwen4-35b",
    accessMode: String = "ask",
    tokenLabel: String? = null,
    usage: UsageTotals? = null,
    usageLoading: Boolean = false,
    toolCount: Int? = null,
    placeholder: String = "چه کاری انجام بشه؟ / دستور، @فایل…",
    onSend: () -> Unit = {},
    onStop: () -> Unit = {},
    onModelClick: () -> Unit = {},
    onSelectAccess: (mode: String) -> Unit = {},
    onAttachClick: () -> Unit = {},
    onTokenClick: (() -> Unit)? = null,
    onContextClick: (() -> Unit)? = null,
    models: List<String> = emptyList(),
    selectedModelId: String? = null,
    onSelectModel: (String) -> Unit = {},
) {
    var fileMenuOpen by remember { mutableStateOf(false) }
    var accessMenuOpen by remember { mutableStateOf(false) }
    var tokenMenuOpen by remember { mutableStateOf(false) }
    var modelMenuOpen by remember { mutableStateOf(false) }

    Surface(color = MaterialTheme.colorScheme.surface, modifier = modifier.fillMaxWidth()) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 10.dp)) {
            // ── Text field with send inside it (LEFT edge in RTL) ──
            Box(Modifier.fillMaxWidth()) {
                OutlinedTextField(
                    value = value,
                    onValueChange = onValueChange,
                    modifier = Modifier
                        .fillMaxWidth()
                        .border(1.5.dp, ShopLine, RoundedCornerShape(14.dp)),
                    placeholder = { Text(placeholder) },
                    shape = RoundedCornerShape(14.dp),
                    maxLines = 4,
                    leadingIcon = null,
                )
                if (isStreaming) {
                    Box(
                        Modifier
                            .align(Alignment.CenterStart)
                            .padding(start = 6.dp)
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
                            .align(Alignment.CenterStart)
                            .padding(start = 6.dp)
                            .size(38.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(Brush.linearGradient(listOf(ShopPrimaryDark, Color(0xFF3B82F6), ShopCyan)))
                            .clickable(enabled = value.isNotBlank()) { onSend() },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(Icons.AutoMirrored.Filled.Send, contentDescription = "ارسال", tint = Color.White, modifier = Modifier.size(18.dp))
                    }
                }
            }

            // ── Row 2 ──
            Row(
                Modifier.fillMaxWidth().padding(top = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                // مدل — wide flex button, keeps the name
                GhostButton(
                    label = "🤖 $modelName",
                    expanded = modelMenuOpen,
                    onClick = { modelMenuOpen = !modelMenuOpen },
                    onDismiss = { modelMenuOpen = false },
                    modifier = Modifier.weight(1f),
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

                GhostButton(
                    // Real total once GET /usage has answered; `tokenLabel`
                    // is only a caller-supplied fallback, never a guess.
                    label = "⚡ " + (usage?.let { "${faNumber(it.total_tokens)} توکن" } ?: tokenLabel ?: "توکن"),
                    expanded = tokenMenuOpen,
                    onClick = {
                        // Opening the popover refreshes the counters, so the
                        // numbers on screen are never older than the last open.
                        if (!tokenMenuOpen) onTokenClick?.invoke()
                        tokenMenuOpen = !tokenMenuOpen
                    },
                    onDismiss = { tokenMenuOpen = false },
                ) {
                    Column(Modifier.padding(8.dp)) {
                        Text("⚡ مصرف توکن", fontWeight = FontWeight.Bold, style = MaterialTheme.typography.labelMedium)
                        val u = usage
                        when {
                            u == null && usageLoading -> Text(
                                "در حال دریافت…",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            u == null -> Text(
                                "آماری ثبت نشده",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            else -> {
                                TokenRow("ورودی", "${faNumber(u.prompt_tokens)} توکن")
                                TokenRow("خروجی", "${faNumber(u.completion_tokens)} توکن")
                                TokenRow(
                                    "کش (هیت)",
                                    buildString {
                                        append(faNumber(u.cached_tokens))
                                        append(" توکن")
                                        // The window size is unknown, so the
                                        // cache ratio is only shown against
                                        // what this run actually sent.
                                        if (u.prompt_tokens > 0) {
                                            append(" · ")
                                            append((u.cached_tokens * 100) / u.prompt_tokens)
                                            append("٪")
                                        }
                                    },
                                )
                                TokenRow("جمع مصرف", "${faNumber(u.total_tokens)} توکن")
                                TokenRow("تعداد درخواست‌ها", faNumber(u.requests))
                                DropdownMenuItem(
                                    text = { Text("کانتکس (آخرین درخواست): ${faNumber(u.last_prompt_tokens)} توکن") },
                                    onClick = { tokenMenuOpen = false; onContextClick?.invoke() },
                                )
                            }
                        }
                        DropdownMenuItem(
                            text = { Text("بروزرسانی") },
                            onClick = { tokenMenuOpen = false; onTokenClick?.invoke() },
                        )
                    }
                }

                GhostButton(
                    label = "🔓 ${accessLabelFor(accessMode)}",
                    expanded = accessMenuOpen,
                    onClick = { accessMenuOpen = !accessMenuOpen },
                    onDismiss = { accessMenuOpen = false },
                ) {
                    listOf(
                        "full" to "همهٔ ابزارها",
                        "readonly" to "بدون نوشتن",
                        "ask" to "تأیید هر عملیات",
                    ).forEach { (mode, hint) ->
                        DropdownMenuItem(
                            text = { Text("${accessLabelFor(mode)} · $hint") },
                            onClick = { accessMenuOpen = false; onSelectAccess(mode) },
                        )
                    }
                }

                GhostButton(
                    label = "📎",
                    expanded = fileMenuOpen,
                    onClick = { fileMenuOpen = !fileMenuOpen },
                    onDismiss = { fileMenuOpen = false },
                ) {
                    DropdownMenuItem(
                        text = { Text("🖼️ انتخاب عکس") },
                        onClick = { fileMenuOpen = false; onAttachClick() },
                    )
                    DropdownMenuItem(
                        text = { Text("📄 انتخاب فایل") },
                        onClick = { fileMenuOpen = false; onAttachClick() },
                    )
                }

                // خیلی ریز: چند ابزار الان در دسترس مدل است.
                toolCount?.let { count ->
                    Text(
                        "${faNumber(count.toLong())} ابزار",
                        fontSize = 9.sp,
                        color = ShopMuted,
                        modifier = Modifier.padding(start = 2.dp),
                    )
                }
            }
        }
    }
}

/**
 * One ghost button of row 2 with its popover anchored to the button.
 * Material3 anchors DropdownMenu to the Box — placing the anchor Box
 * around the button makes the menu open from the button (design
 * .popabove: above the button).
 */
@Composable
private fun GhostButton(
    label: String,
    expanded: Boolean,
    onClick: () -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    Box(modifier) {
        Box(
            Modifier
                .height(32.dp)
                .clip(RoundedCornerShape(10.dp))
                .border(1.5.dp, ShopLine, RoundedCornerShape(10.dp))
                .background(MaterialTheme.colorScheme.surface)
                .clickable { onClick() },
            contentAlignment = Alignment.Center,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                modifier = Modifier.padding(horizontal = 8.dp),
            ) {
                Text(label, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurface, maxLines = 1)
                Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(13.dp))
            }
        }
        DropdownMenu(
            expanded = expanded,
            onDismissRequest = onDismiss,
        ) { content() }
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

/** Persian label for an access mode (`full` / `readonly` / `ask`). */
private fun accessLabelFor(mode: String): String = when (mode) {
    "full" -> "کامل"
    "readonly" -> "فقط‌خواندنی"
    else -> "بپرس"
}

/**
 * Group an integer with Persian digits and a `٬` thousands separator
 * (e.g. 10162221 → ۱۰٬۱۶۲٬۲۲۱). `StoreReportsScreen` has its own
 * private copy; this file may not reach into it.
 */
private fun faNumber(value: Long): String {
    val digits = "۰۱۲۳۴۵۶۷۸۹"
    val negative = value < 0
    val raw = kotlin.math.abs(value).toString()
    val grouped = StringBuilder()
    for (i in raw.indices) {
        if (i > 0 && (raw.length - i) % 3 == 0) grouped.append('٬')
        grouped.append(digits[raw[i] - '0'])
    }
    return (if (negative) "−" else "") + grouped
}

@Preview(name = "Composer light", showBackground = true, widthDp = 390)
@Composable
private fun ComposerLightPreview() {
    RustAiShopTheme(darkTheme = false) {
        Composer(
            value = "سفارش‌ها رو نشون بده",
            onValueChange = {},
            modelName = "qwen4-35b",
            accessMode = "full",
            tokenLabel = "10.1M توکن",
            usage = UsageTotals(
                prompt_tokens = 2_179_542,
                completion_tokens = 33_635,
                cached_tokens = 7_949_044,
                total_tokens = 10_162_221,
                requests = 418,
                last_prompt_tokens = 251_000,
            ),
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
            tokenLabel = "10.1M توکن",
        )
    }
}
