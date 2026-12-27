package ai.rustaishop.ui.chat

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.SmartToy
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import ai.rustaishop.ui.components.ApprovalCard
import ai.rustaishop.ui.components.Composer
import ai.rustaishop.ui.components.MessageBubble
import ai.rustaishop.ui.components.ToolStepChip
import ai.rustaishop.ui.theme.ShopLine
import kotlinx.coroutines.flow.collectLatest

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatScreen(
    viewModel: ChatViewModel,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val listState = rememberLazyListState()
    val clipboard = LocalClipboardManager.current
    val snackbarHostState = remember { SnackbarHostState() }
    var modelMenuOpen by remember { mutableStateOf(false) }
    var accessMenuOpen by remember { mutableStateOf(false) }

    LaunchedEffect(state.messages.size) {
        if (state.messages.isNotEmpty()) {
            listState.animateScrollToItem(state.messages.lastIndex)
        }
    }
    LaunchedEffect(state.errorFa, state.modelsErrorFa) {
        val msg = state.errorFa ?: state.modelsErrorFa
        if (msg != null) {
            snackbarHostState.showSnackbar(msg)
            viewModel.consumeError()
        }
    }

    Box(modifier = modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize()) {
            // Top status row under the shared TopBar (health/model are in TopBar).
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    state.sessionTitle,
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.weight(1f),
                )
                if (state.isStreaming) {
                    Text("در حال پاسخ…", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.primary)
                }
            }

            LazyColumn(
                state = listState,
                modifier = Modifier.weight(1f).fillMaxWidth().padding(horizontal = 14.dp),
                contentPadding = PaddingValues(vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (state.messages.isEmpty()) {
                    item {
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = MaterialTheme.colorScheme.surfaceContainerHigh,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                "سلام! چه کاری برای فروشگاه انجام بدهم؟\nمثلاً: «سفارش‌های امروز رو نشون بده»",
                                style = MaterialTheme.typography.bodyMedium,
                                modifier = Modifier.padding(16.dp),
                            )
                        }
                    }
                }
                items(state.messages, key = { it.id }) { msg ->
                    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        msg.steps.forEach { step ->
                            ToolStepChip(
                                toolName = step.toolName,
                                statusLabel = step.statusLabel,
                                isDone = step.isDone,
                            )
                        }
                        val isUser = msg.role == "user"
                        val isError = msg.role == "error"
                        MessageBubble(
                            text = if (msg.text.isEmpty() && msg.isStreaming) "…" else msg.text,
                            isUser = isUser,
                            onCopyClick = if (msg.text.isNotBlank()) {
                                { clipboard.setText(AnnotatedString(msg.text)) }
                            } else null,
                        )
                        if (isError) {
                            Text(
                                "پیام خطا نمایش داده شد؛ دوباره تلاش کنید.",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.error,
                            )
                        }
                    }
                }
                state.pendingApproval?.let { pending ->
                    item(key = "approval-${pending.tool}-${pending.argHashShort}") {
                        ApprovalCard(
                            toolName = pending.tool,
                            argumentSummary = pending.summaryFa,
                            argHash = pending.argHashShort,
                            onApprove = { viewModel.approvePending() },
                            onReject = { viewModel.rejectPending() },
                        )
                    }
                }
            }

            // Composer (shared) + model chip row below it (per design 01-main C).
            Box(Modifier.fillMaxWidth()) {
                Composer(
                    value = state.composerText,
                    onValueChange = viewModel::onComposerChange,
                    isStreaming = state.isStreaming,
                    modelName = state.selectedModelLabel,
                    onSend = { viewModel.send() },
                    onStop = { viewModel.stop() },
                    onModelClick = { modelMenuOpen = true },
                    onAccessClick = { accessMenuOpen = true },
                    onAttachClick = { },
                )
                // Model picker dropdown anchored to the composer.
                DropdownMenu(
                    expanded = modelMenuOpen,
                    onDismissRequest = { modelMenuOpen = false },
                    modifier = Modifier.padding(top = 4.dp),
                ) {
                    if (state.models.isEmpty()) {
                        DropdownMenuItem(
                            text = { Text("مدلی در دسترس نیست — اتصال را بررسی کنید") },
                            onClick = { modelMenuOpen = false; viewModel.loadModels() },
                        )
                    } else {
                        state.models.forEach { id ->
                            DropdownMenuItem(
                                text = {
                                    Row(verticalAlignment = Alignment.CenterVertically) {
                                        Icon(Icons.Filled.SmartToy, contentDescription = null)
                                        Text(id, modifier = Modifier.padding(start = 8.dp))
                                        if (id == state.selectedModelId) {
                                            Text("  فعلی", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.primary)
                                        }
                                    }
                                },
                                onClick = {
                                    viewModel.selectModel(id)
                                    modelMenuOpen = false
                                },
                            )
                        }
                    }
                    DropdownMenuItem(
                        text = { Text("بارگذاری مجدد فهرست مدل‌ها") },
                        onClick = { modelMenuOpen = false; viewModel.loadModels() },
                    )
                }
                DropdownMenu(
                    expanded = accessMenuOpen,
                    onDismissRequest = { accessMenuOpen = false },
                ) {
                    listOf(
                        "دسترسی کامل" to "همهٔ ابزارها",
                        "فقط‌خواندنی" to "بدون نوشتن",
                        "بپرس" to "تأیید هر عملیات",
                    ).forEach { (label, hint) ->
                        DropdownMenuItem(
                            text = { Text("$label  ·  $hint") },
                            onClick = { accessMenuOpen = false },
                        )
                    }
                }
            }

            // Model chip strip (tap targets when the dropdown is anchored oddly).
            ModelChipStrip(
                models = state.models,
                selectedId = state.selectedModelId,
                onSelect = viewModel::selectModel,
                onReload = { viewModel.loadModels() },
            )
        }
        SnackbarHost(
            hostState = snackbarHostState,
            modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 8.dp),
        )
    }
}

@Composable
private fun ModelChipStrip(
    models: List<String>,
    selectedId: String?,
    onSelect: (String) -> Unit,
    onReload: () -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(Icons.Filled.SmartToy, contentDescription = "مدل", tint = MaterialTheme.colorScheme.primary)
        if (models.isEmpty()) {
            Text(
                "مدل فعالی نیست",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            TextButton(onClick = onReload) { Text("تلاش مجدد") }
        } else {
            models.take(4).forEach { id ->
                val selected = id == selectedId
                Box(
                    Modifier
                        .clip(RoundedCornerShape(50))
                        .background(if (selected) MaterialTheme.colorScheme.primary else Color.Transparent)
                        .border(1.dp, if (selected) MaterialTheme.colorScheme.primary else ShopLine, RoundedCornerShape(50))
                        .clickable { onSelect(id) }
                        .padding(horizontal = 10.dp, vertical = 5.dp),
                ) {
                    Text(
                        id,
                        style = MaterialTheme.typography.labelSmall,
                        color = if (selected) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurface,
                    )
                }
            }
        }
        Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
