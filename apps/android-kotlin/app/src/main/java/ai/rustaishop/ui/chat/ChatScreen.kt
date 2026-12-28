package ai.rustaishop.ui.chat

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.NativeBackend
import ai.rustaishop.core.UsageTotals
import ai.rustaishop.ui.components.ApprovalCard
import ai.rustaishop.ui.components.Composer
import ai.rustaishop.ui.components.MessageBubble
import ai.rustaishop.ui.components.ToolStepChip
import ai.rustaishop.ui.components.ThinkingIndicator
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch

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

    // The composer's دسترسی/توکن popovers talk to GET|PUT /access and
    // GET /usage. ChatViewModel's client is private and AppNav owns the
    // shared instance, so this screen builds its own against the same
    // in-process bridge: same default base URL and the same bearer token
    // NativeBackend mints for the bridge.
    val client = remember {
        ApiClient(baseUrl = ApiClient.DEFAULT_BASE_URL, tokenProvider = { NativeBackend.token })
    }
    val scope = rememberCoroutineScope()
    var accessMode by remember { mutableStateOf("ask") }
    var usage by remember { mutableStateOf<UsageTotals?>(null) }
    var usageLoading by remember { mutableStateOf(false) }
    var toolCount by remember { mutableStateOf<Int?>(null) }

    LaunchedEffect(Unit) {
        val r = client.access()
        // A failed read keeps the safe default (`ask`): the popover just
        // shows the starting mode until the user picks one.
        if (r is CallResult.Ok) accessMode = r.value.mode
        // How many tools the model is offered — shown tiny in the composer.
        when (val t = client.tools()) {
            is CallResult.Ok -> toolCount = t.value.size
            else -> Unit
        }
    }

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
                        if (msg.isStreaming) {
                            ThinkingIndicator()
                        }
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

            // Composer (shared) — model/access popovers are inside Composer per design.
            Composer(
                value = state.composerText,
                onValueChange = viewModel::onComposerChange,
                isStreaming = state.isStreaming,
                modelName = state.selectedModelLabel,
                onSend = { viewModel.send() },
                onStop = { viewModel.stop() },
                onModelClick = { },
                onSelectAccess = { mode ->
                    scope.launch {
                        val r = client.setAccess(mode)
                        // A refused mode (400) keeps the previous one on the button.
                        if (r is CallResult.Ok) accessMode = r.value.mode
                    }
                },
                onTokenClick = {
                    scope.launch {
                        usageLoading = true
                        usage = when (val r = client.usage()) {
                            is CallResult.Ok -> r.value
                            else -> null
                        }
                        usageLoading = false
                    }
                },
                accessMode = accessMode,
                usage = usage,
                usageLoading = usageLoading,
                toolCount = toolCount,
                onAttachClick = { },
                models = state.models,
                selectedModelId = state.selectedModelId,
                onSelectModel = viewModel::selectModel,
            )
        }
        SnackbarHost(
            hostState = snackbarHostState,
            modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 8.dp),
        )
    }
}
