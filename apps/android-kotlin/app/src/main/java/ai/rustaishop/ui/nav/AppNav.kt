package ai.rustaishop.ui.nav

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.Surface
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.LogEntryDto
import ai.rustaishop.ui.chat.ChatScreen
import ai.rustaishop.ui.chat.ChatViewModel
import ai.rustaishop.ui.chat.ToolStepUi
import ai.rustaishop.ui.components.ShopTab
import ai.rustaishop.ui.components.TopBar
import ai.rustaishop.ui.drawer.DrawerContent
import ai.rustaishop.ui.drawer.DrawerViewModel
import ai.rustaishop.ui.drawer.ProxyUiState
import ai.rustaishop.ui.drawer.QuickSetting
import ai.rustaishop.ui.drawer.QuickSettingsDrawer
import ai.rustaishop.ui.settings.AgentSettingsScreen
import ai.rustaishop.ui.settings.AppearanceScreen
import ai.rustaishop.ui.settings.DataSettingsScreen
import ai.rustaishop.ui.settings.InventoryScreen
import ai.rustaishop.ui.settings.OrderCreateScreen
import ai.rustaishop.ui.settings.OrderDetailScreen
import ai.rustaishop.ui.settings.PluginsScreen
import ai.rustaishop.ui.settings.ProductEditScreen
import ai.rustaishop.ui.settings.ProviderSettingsScreen
import ai.rustaishop.ui.settings.ProvidersScreen
import ai.rustaishop.ui.settings.SettingsHomeScreen
import ai.rustaishop.ui.settings.StoreSettingsScreen
import ai.rustaishop.ui.settings.StoreProductsScreen
import ai.rustaishop.ui.settings.StoreOrdersScreen
import ai.rustaishop.ui.settings.StoreReportsScreen
import ai.rustaishop.ui.shop.ShopScreen
import ai.rustaishop.ui.shop.ShopViewModel
import ai.rustaishop.ui.theme.ShopCyan
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive

/**
 * Which panel the drawer shows: the hamburger opens quick settings
 * (design 01-main F), the three-dot button opens sessions + proxy
 * (design 01-main E). They are two sides of the same drawer shell.
 */
private enum class DrawerMode { Quick, Sessions }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppNav(client: ApiClient, startError: String? = null) {
    // Two drawers, one per top-bar button: the hamburger (left, LTR start)
    // opens quick settings; the three-dot button (right, RTL start) opens
    // sessions + proxy. Material3 anchors a drawer to the layout "start",
    // so the side is chosen by the LayoutDirection each drawer runs under.
    val quickDrawerState = rememberDrawerState(DrawerValue.Closed)
    val sessionsDrawerState = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    var selectedTab by remember { mutableStateOf(ShopTab.Chat) }
    var drawerMode by remember { mutableStateOf(DrawerMode.Quick) }
    var proxyState by remember { mutableStateOf(ProxyUiState.Idle) }
    // Quick-settings sub-pages (design 04/05). Non-null replaces the tab
    // content while the top bar stays, which is how the mockups draw frame B.
    var settingsPage by remember { mutableStateOf<SettingsPage?>(null) }
    // Payloads for the enum's argument-carrying pages (Kotlin enum entries
    // cannot declare their own constructor parameters).
    var editProductId by remember { mutableStateOf<Long?>(null) }
    var detailOrderId by remember { mutableStateOf(0L) }
    // Same for the logs row: the host's JSONL log through `logs.read`.
    var logsOpen by remember { mutableStateOf(false) }

    val chatViewModel: ChatViewModel = viewModel(
        factory = ChatViewModel.factory(client, agentRunner = { task, sessionId, onSteps ->
            runAgentSteps(client, task, sessionId, onSteps)
        }),
    )
    val shopViewModel: ShopViewModel = viewModel(factory = ShopViewModel.factory(client))
    val drawerViewModel: DrawerViewModel = viewModel(factory = DrawerViewModel.factory(client))
    val chatState by chatViewModel.state.collectAsStateWithLifecycle()
    val drawerStateUi by drawerViewModel.state.collectAsStateWithLifecycle()

    fun openQuickDrawer() {
        drawerMode = DrawerMode.Quick
        scope.launch { if (quickDrawerState.isClosed) quickDrawerState.open() }
    }

    fun openSessionsDrawer() {
        drawerMode = DrawerMode.Sessions
        scope.launch { if (sessionsDrawerState.isClosed) sessionsDrawerState.open() }
    }

    fun onQuickSetting(setting: QuickSetting) {
        scope.launch { quickDrawerState.close() }
        when (setting) {
            QuickSetting.Providers -> settingsPage = SettingsPage.Providers
            QuickSetting.Plugins -> settingsPage = SettingsPage.Plugins
            QuickSetting.Full -> settingsPage = SettingsPage.Full
            QuickSetting.Logs -> logsOpen = true
            // Skills and MCP still have no destination screen; they close the
            // drawer rather than pretend to navigate.
            else -> Unit
        }
    }

    // Sheet side follows the layout direction. Theme.kt forces RTL for the
    // whole app, so "start" is the right edge: the quick drawer (hamburger)
    // anchors there and its sheet slides in right-to-left, while the top bar —
    // composed under this same RTL scope — puts the hamburger on the right
    // and the three-dot on the left.
    ModalNavigationDrawer(
        drawerState = quickDrawerState,
        drawerContent = {
            if (drawerMode == DrawerMode.Quick) {
                ModalDrawerSheet(drawerContainerColor = MaterialTheme.colorScheme.surface) {
                    QuickSettingsDrawer(
                        onOpen = { setting -> onQuickSetting(setting) },
                        onClose = { scope.launch { quickDrawerState.close() } },
                        providerSummary = "${chatState.models.size} مدل · ${chatState.selectedModelLabel} فعال",
                        pluginSummary = "${drawerStateUi.plugins.size} پلاگین · ${drawerStateUi.plugins.count { it.enabled }} فعال",
                        skillSummary = "ابزارهای تعریف‌شده از GET /tools",
                        logSummary = "رخدادهای هارنس و پلاگین‌ها",
                        mcpSummary = "سرورها و ابزارهای خارجی",
                    )
                }
            }
        },
    ) {
        // Three-dot drawer: it sits on the left, so its host runs under LTR
        // and the sheet slides in from the left. Only the host needs that
        // direction — the sheet content and the scaffold below re-assert RTL
        // so the Persian UI keeps the app's own direction.
        CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
            ModalNavigationDrawer(
                drawerState = sessionsDrawerState,
                drawerContent = {
                    if (drawerMode == DrawerMode.Sessions) {
                        CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Rtl) {
                            ModalDrawerSheet(drawerContainerColor = MaterialTheme.colorScheme.surface) {
                                Row(
                                    modifier = Modifier.fillMaxWidth().background(
                                        Brush.horizontalGradient(listOf(ShopPrimaryDark, Color(0xFF3B82F6), ShopCyan)),
                                    ).padding(horizontal = 16.dp, vertical = 12.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text("⋮ منو", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.ExtraBold, color = Color.White, modifier = Modifier.weight(1f))
                                    IconButton(onClick = { scope.launch { sessionsDrawerState.close() } }, modifier = Modifier.size(28.dp).clip(RoundedCornerShape(9.dp)).background(Color.White.copy(alpha = 0.16f))) {
                                        Icon(Icons.Filled.Close, contentDescription = "بستن", tint = Color.White, modifier = Modifier.size(16.dp))
                                    }
                                }
                                DrawerContent(
                                    viewModel = drawerViewModel,
                                    onSessionSelected = { session ->
                                        chatViewModel.selectSession(session.id, session.title)
                                        scope.launch { sessionsDrawerState.close() }
                                    },
                                    onSessionRenamed = { session ->
                                        chatViewModel.renameSession(session.id, session.title)
                                    },
                                    proxyState = proxyState,
                                    onProxyToggle = {
                                        proxyState = when (proxyState) {
                                            ProxyUiState.Connecting -> ProxyUiState.Failed
                                            ProxyUiState.Failed -> ProxyUiState.Idle
                                            else -> ProxyUiState.Connecting
                                        }
                                        if (proxyState == ProxyUiState.Connecting) {
                                            scope.launch {
                                                kotlinx.coroutines.delay(1_200)
                                                if (proxyState == ProxyUiState.Connecting) proxyState = ProxyUiState.Failed
                                            }
                                        }
                                    },
                                )
                            }
                        }
                    }
                },
            ) {
                CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Rtl) {
                    Scaffold(
                        topBar = {
                            TopBar(
                                selectedTab = selectedTab,
                                onTabSelected = {
                                    // Picking a tab leaves any open sub-page,
                                    // so the tab the user tapped is what they get.
                                    selectedTab = it
                                    settingsPage = null
                                },
                                onMenuClick = { openQuickDrawer() },
                                onMoreClick = { openSessionsDrawer() },
                                // model name is NOT shown under the tabs (design)
                            )
                        },
                    ) { padding ->
                        Box(Modifier.fillMaxSize().padding(padding)) {
                            if (startError != null) {
                                // Bridge failed to start: show the native diagnostic right
                                // here instead of making the user dig through logcat.
                                Surface(
                                    color = MaterialTheme.colorScheme.errorContainer,
                                    modifier = Modifier.align(Alignment.TopCenter).fillMaxWidth().padding(12.dp),
                                ) {
                                    Text(
                                        "سرور داخلی اجرا نشد:\n$startError",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onErrorContainer,
                                        modifier = Modifier.padding(12.dp),
                                    )
                                }
                            }
                            when (settingsPage) {
                                SettingsPage.Providers -> ProvidersScreen(
                                    client = client,
                                    onBack = { settingsPage = null },
                                )
                                SettingsPage.Plugins -> PluginsScreen(
                                    client = client,
                                    onBack = { settingsPage = null },
                                )
                                SettingsPage.Full -> SettingsHomeScreen(
                                    client = client,
                                    onBack = { settingsPage = null },
                                    onOpenStoreSettings = {
                                        settingsPage = SettingsPage.StoreSettings
                                    },
                                    onOpenStoreProducts = {
                                        settingsPage = SettingsPage.StoreProducts
                                    },
                                    onOpenStoreOrders = {
                                        settingsPage = SettingsPage.StoreOrders
                                    },
                                    onOpenStoreReports = {
                                        settingsPage = SettingsPage.StoreReports
                                    },
                                    onOpenProviderSettings = {
                                        settingsPage = SettingsPage.ProviderSettings
                                    },
                                    onOpenAgentSettings = {
                                        settingsPage = SettingsPage.AgentSettings
                                    },
                                    onOpenDataSettings = { settingsPage = SettingsPage.DataSettings },
                                    onOpenAppearance = { settingsPage = SettingsPage.Appearance },
                                    onOpenInventory = { settingsPage = SettingsPage.Inventory },
                                )
                                SettingsPage.StoreSettings -> StoreSettingsScreen(
                                    client = client,
                                    onBack = { settingsPage = SettingsPage.Full },
                                )
                                SettingsPage.StoreProducts -> StoreProductsScreen(
                                    client = client,
                                    onBack = { settingsPage = SettingsPage.Full },
                                    onAddProduct = {
                                        editProductId = null
                                        settingsPage = SettingsPage.ProductEdit
                                    },
                                )
                                SettingsPage.StoreOrders -> StoreOrdersScreen(
                                    client = client,
                                    onBack = { settingsPage = SettingsPage.Full },
                                    onOpenDetail = { id ->
                                        detailOrderId = id
                                        settingsPage = SettingsPage.OrderDetail
                                    },
                                    onCreateOrder = { settingsPage = SettingsPage.OrderCreate },
                                )
                                SettingsPage.StoreReports -> StoreReportsScreen(
                                    client = client,
                                    onBack = { settingsPage = SettingsPage.Full },
                                )
                                SettingsPage.ProductEdit -> ProductEditScreen(
                                    client = client,
                                    productId = editProductId,
                                    onBack = { settingsPage = SettingsPage.StoreProducts },
                                    onSaved = { settingsPage = SettingsPage.StoreProducts },
                                )
                                SettingsPage.Inventory -> InventoryScreen(
                                    client = client,
                                    onBack = { settingsPage = SettingsPage.Full },
                                )
                                SettingsPage.OrderDetail -> OrderDetailScreen(
                                    client = client,
                                    orderId = detailOrderId,
                                    onBack = { settingsPage = SettingsPage.StoreOrders },
                                    onOrderUpdated = { settingsPage = SettingsPage.StoreOrders },
                                )
                                SettingsPage.OrderCreate -> OrderCreateScreen(
                                    client = client,
                                    onBack = { settingsPage = SettingsPage.StoreOrders },
                                    onCreated = { settingsPage = SettingsPage.StoreOrders },
                                )
                                SettingsPage.AgentSettings -> AgentSettingsScreen(
                                    onBack = { settingsPage = SettingsPage.Full },
                                )
                                SettingsPage.DataSettings -> DataSettingsScreen(
                                    onBack = { settingsPage = SettingsPage.Full },
                                )
                                SettingsPage.ProviderSettings -> ProviderSettingsScreen(
                                    client = client,
                                    models = chatState.models,
                                    selectedModel = chatState.selectedModelId,
                                    onSelectModel = { id -> chatViewModel.selectModel(id) },
                                    onBack = { settingsPage = SettingsPage.Full },
                                )
                                SettingsPage.Appearance -> AppearanceScreen(
                                    onBack = { settingsPage = SettingsPage.Full },
                                )
                                null -> when (selectedTab) {
                                    ShopTab.Chat -> ChatScreen(viewModel = chatViewModel)
                                    // The shop's تنظیمات button takes the same quick-settings
                                    // panel the hamburger opens; it was passed the default
                                    // no-op lambda, so the button looked live and did nothing.
                                    ShopTab.Shop -> ShopScreen(
                                        viewModel = shopViewModel,
                                        onOpenSettings = { settingsPage = SettingsPage.StoreSettings },
                                    )
                                    ShopTab.Assistant -> AssistantPlaceholder(onOpenShop = { selectedTab = ShopTab.Shop })
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (logsOpen) {
        LogsDialog(client = client, onDismiss = { logsOpen = false })
    }
}

/**
 * A quick-settings sub-page (design `04-settings-quick` B/C/D and
 * `05-settings-full`), shown in place of the tab content while the top bar
 * stays — the way the mockups draw frame B.
 *
 * Only [Providers] exists so far. The other rows still close the drawer
 * rather than naming a page that is not built, which is the honest failure
 * mode this enum replaces for the one destination that does exist.
 */
private enum class SettingsPage {
    Providers,
    Plugins,
    Full,
    StoreSettings,
    StoreProducts,
    StoreOrders,
    StoreReports,
    /** Product editor; payload lives in `editProductId`. */
    ProductEdit,
    Inventory,
    /** Order detail; payload lives in `detailOrderId`. */
    OrderDetail,
    OrderCreate,
    ProviderSettings,
    AgentSettings,
    DataSettings,
    Appearance,
}

/**
 * Assistant tab stub (design 03-assistant is a later phase). Kept honest:
 * it only links to the real shop instead of faking data.
 */
@Composable
private fun AssistantPlaceholder(onOpenShop: () -> Unit) {
    Column(Modifier.fillMaxSize().padding(16.dp)) {
        Text("دستیار", style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Bold)
        Text(
            "صفحهٔ دستیار در فاز بعد (طرح 03-assistant) اضافه می‌شود. فعلاً از تب فروشگاه استفاده کنید.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(vertical = 8.dp),
        )
        TextButton(onClick = onOpenShop) { Text("رفتن به فروشگاه") }
    }
}

/**
 * "لاگ‌ها" row: the host's structured log through `logs.read`.
 *
 * Served by the `tool-logs` plugin over the same `POST /call` bridge as every
 * other tool — no separate log endpoint. When the bundle is not shipped the
 * server answers with its own "no loaded plugin provides the tool" message,
 * so the row reports a cause instead of showing an empty list.
 */
@Composable
private fun LogsDialog(client: ApiClient, onDismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    var entries by remember { mutableStateOf<List<LogEntryDto>?>(null) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var loading by remember { mutableStateOf(true) }
    var copied by remember { mutableStateOf(false) }
    val clipboard = LocalClipboardManager.current

    /** The loaded entries as plain text, one per line, ready to paste. */
    fun copyLogs() {
        val text = entries.orEmpty().joinToString("\n") { entry ->
            listOfNotNull(
                entry.timestamp?.takeIf(String::isNotBlank),
                entry.level?.uppercase(),
                entry.message,
            ).joinToString("  ")
        }
        if (text.isNotBlank()) {
            clipboard.setText(AnnotatedString(text))
            copied = true
        }
    }

    suspend fun load() {
        loading = true
        errorFa = null
        when (val r = client.logs(limit = 200)) {
            is CallResult.Ok -> entries = r.value
            is CallResult.Error -> {
                entries = null
                errorFa = r.messageFa
            }
            is CallResult.ApprovalRequired -> errorFa = "خطای غیرمنتظره در دریافت لاگ‌ها."
        }
        loading = false
    }

    LaunchedEffect(Unit) { load() }
    // Copy confirmation clears itself so the button reads as a state, not a
    // second action.
    LaunchedEffect(copied) {
        if (copied) {
            kotlinx.coroutines.delay(2_000)
            copied = false
        }
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("لاگ‌های هسته") },
        text = {
            Column(
                Modifier
                    .fillMaxWidth()
                    .heightIn(max = 420.dp)
                    .verticalScroll(rememberScrollState()),
            ) {
                // Toolbar: how many entries are loaded and a copy button, so
                // the whole log can be pasted into a bug report as-is.
                Row(
                    Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        // orEmpty(): `entries` is a delegated property, so the
                        // compiler cannot smart-cast it after isNullOrEmpty.
                        if (entries.isNullOrEmpty()) "—" else "${entries.orEmpty().size} رخداد",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(
                        onClick = { copyLogs() },
                        enabled = !entries.isNullOrEmpty(),
                    ) {
                        Text(if (copied) "کپی شد ✓" else "کپی")
                    }
                }
                if (loading) {
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        CircularProgressIndicator(Modifier.size(16.dp))
                        Text("در حال خواندن…", style = MaterialTheme.typography.bodySmall)
                    }
                }
                errorFa?.let { msg ->
                    Text(
                        msg,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.padding(bottom = 6.dp),
                    )
                }
                if (!loading && errorFa == null && entries.isNullOrEmpty()) {
                    Text(
                        "لاگی ثبت نشده است.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(vertical = 6.dp),
                    )
                }
                entries?.forEach { entry ->
                    val tone = when (entry.level?.lowercase()) {
                        "error" -> MaterialTheme.colorScheme.error
                        "warn", "warning" -> MaterialTheme.colorScheme.tertiary
                        else -> MaterialTheme.colorScheme.onSurfaceVariant
                    }
                    Row(
                        Modifier.fillMaxWidth().padding(vertical = 3.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            entry.timestamp.orEmpty().take(19),
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Text(
                            entry.level.orEmpty().uppercase(),
                            style = MaterialTheme.typography.labelSmall,
                            fontWeight = FontWeight.Bold,
                            color = tone,
                        )
                        Text(
                            entry.message.orEmpty(),
                            style = MaterialTheme.typography.labelSmall,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = { scope.launch { load() } }) { Text("تازه‌سازی") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("بستن") } },
    )
}

/**
 * Drive `agent.run` for ToolStep chips. The plain `/v1/chat/completions`
 * stream fills the bubble; this call only contributes the step log
 * (`steps[].tool_calls[].name`). Failures are silent — chips are
 * supplementary to the answer text. Runs on a background thread via
 * the blocking OkHttp call inside `callTool` (Dispatchers.IO there).
 */
private fun runAgentSteps(
    client: ApiClient,
    task: String,
    sessionId: String,
    onSteps: (List<ToolStepUi>) -> Unit,
) {
    Thread {
        val input = kotlinx.serialization.json.buildJsonObject {
            put("task", kotlinx.serialization.json.JsonPrimitive(task))
            put("session_id", kotlinx.serialization.json.JsonPrimitive(sessionId))
        }
        val result = kotlinx.coroutines.runBlocking {
            client.callTool(
                tool = "agent.run",
                input = input,
                serializer = kotlinx.serialization.json.JsonElement.serializer(),
            )
        }
        if (result is ai.rustaishop.core.CallResult.Ok) {
            onSteps(parseAgentSteps(result.value))
        }
    }.start()
}

private fun parseAgentSteps(root: kotlinx.serialization.json.JsonElement): List<ToolStepUi> {
    val obj = root as? JsonObject ?: return emptyList()
    val stepsArr = obj["steps"] as? JsonArray ?: return emptyList()
    val out = mutableListOf<ToolStepUi>()
    var idx = 0
    for (stepEl in stepsArr) {
        val step = stepEl as? JsonObject ?: continue
        val calls = step["tool_calls"] as? JsonArray ?: continue
        for (callEl in calls) {
            val call = callEl as? JsonObject ?: continue
            val name = call["name"]?.jsonPrimitive?.contentOrNull ?: "ابزار"
            out += ToolStepUi(id = "step-$idx", toolName = name, statusLabel = "اجرا شد", isDone = true)
            idx++
        }
    }
    return out
}
