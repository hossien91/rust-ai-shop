package ai.rustaishop.ui.nav

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.Surface
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import ai.rustaishop.core.ApiClient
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

    // Hamburger (left): quick settings. LTR makes "start" the left edge the
    // button sits on; the sheet is opaque so the panel reads as a panel.
    CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
        ModalNavigationDrawer(
            drawerState = quickDrawerState,
            drawerContent = {
                if (drawerMode == DrawerMode.Quick) {
                    ModalDrawerSheet(drawerContainerColor = MaterialTheme.colorScheme.surface) {
                        QuickSettingsDrawer(
                            onOpen = { scope.launch { quickDrawerState.close() } },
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
            // Three-dot (right): sessions + proxy. Runs under the app's RTL
            // direction, so "start" is the right edge where the button sits.
            ModalNavigationDrawer(
                drawerState = sessionsDrawerState,
                drawerContent = {
                    if (drawerMode == DrawerMode.Sessions) {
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
                },
            ) {
        Scaffold(
            topBar = {
                TopBar(
                    selectedTab = selectedTab,
                    onTabSelected = { selectedTab = it },
                    onMenuClick = { openQuickDrawer() },
                    onMoreClick = { openSessionsDrawer() },
                    modelLabel = chatState.selectedModelId,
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
                when (selectedTab) {
                    ShopTab.Chat -> ChatScreen(viewModel = chatViewModel)
                    // The shop's تنظیمات button takes the same quick-settings
                    // panel the hamburger opens; it was passed the default
                    // no-op lambda, so the button looked live and did nothing.
                    ShopTab.Shop -> ShopScreen(
                        viewModel = shopViewModel,
                        onOpenSettings = { openQuickDrawer() },
                    )
                    ShopTab.Assistant -> AssistantPlaceholder(onOpenShop = { selectedTab = ShopTab.Shop })
                }
            }
        }
            }
        }
    }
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
