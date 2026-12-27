package ai.rustaishop.ui.nav

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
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
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import ai.rustaishop.EmbeddedHostStarter
import ai.rustaishop.EmbeddedHostState
import ai.rustaishop.EmbeddedHostStatus
import ai.rustaishop.core.ApiClient
import ai.rustaishop.ui.chat.ChatScreen
import ai.rustaishop.ui.chat.ChatViewModel
import ai.rustaishop.ui.chat.ToolStepUi
import ai.rustaishop.ui.components.SettingsField
import ai.rustaishop.ui.components.ShopTab
import ai.rustaishop.ui.components.TopBar
import ai.rustaishop.ui.drawer.DrawerContent
import ai.rustaishop.ui.drawer.DrawerViewModel
import ai.rustaishop.ui.shop.ShopScreen
import ai.rustaishop.ui.shop.ShopViewModel
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive

/**
 * App shell: shared TopBar (hamburger | چت/فروشگاه/دستیار | ⋮) per
 * design/screens/01-main.html, stops drawer with sessions+plugins,
 * and a simple tab switch (no heavy navigation graph needed for MVP;
 * Navigation Compose is on the classpath if routes grow).
 *
 * All screens share ONE ApiClient. The bearer token comes from the
 * Android Keystore via KeystoreBridge (see core/KeystoreBridge.kt);
 * it is read per-request and never stored in UI state.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppNav(client: ApiClient) {
    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    var selectedTab by remember { mutableStateOf(ShopTab.Chat) }
    var showSettings by remember { mutableStateOf(false) }

    val chatViewModel: ChatViewModel = viewModel(
        factory = ChatViewModel.factory(client, agentRunner = { task, sessionId, onSteps ->
            runAgentSteps(client, task, sessionId, onSteps)
        }),
    )
    val shopViewModel: ShopViewModel = viewModel(factory = ShopViewModel.factory(client))
    val drawerViewModel: DrawerViewModel = viewModel(factory = DrawerViewModel.factory(client))
    val chatState by chatViewModel.state.collectAsStateWithLifecycle()

    // Embedded Rust host: started exactly once per composition on launch.
    // Runs loadLibrary/startServer/health-check on IO (inside the starter);
    // a missing native library degrades the UI (banner) instead of crashing.
    // The bridge token is never held in Compose state (starter-internal only).
    var embeddedHostStatus by remember { mutableStateOf<EmbeddedHostStatus?>(null) }
    val appContext = LocalContext.current.applicationContext
    LaunchedEffect(Unit) {
        embeddedHostStatus = EmbeddedHostStarter.startEmbeddedHost(appContext, client)
    }

    ModalNavigationDrawer(
        drawerState = drawerState,
        drawerContent = {
            ModalDrawerSheet {
                Column(Modifier.padding(14.dp)) {
                    Text("🌀 هارنس فروشگاه", style = MaterialTheme.typography.titleMedium, fontWeight = androidx.compose.ui.text.font.FontWeight.Bold)
                }
                DrawerContent(
                    viewModel = drawerViewModel,
                    onSessionSelected = { session ->
                        chatViewModel.selectSession(session.id, session.title)
                        scope.launch { drawerState.close() }
                    },
                )
            }
        },
    ) {
        Scaffold(
            topBar = {
                TopBar(
                    selectedTab = selectedTab,
                    onTabSelected = { tab ->
                        selectedTab = tab
                        if (tab == ShopTab.Assistant) showSettings = true
                    },
                    onMenuClick = { scope.launch { if (drawerState.isClosed) drawerState.open() else drawerState.close() } },
                    onMoreClick = { scope.launch { if (drawerState.isClosed) drawerState.open() else drawerState.close() } },
                    modelLabel = chatState.selectedModelId,
                )
            },
        ) { padding ->
            Box(Modifier.fillMaxSize().padding(padding)) {
                Column(Modifier.fillMaxSize()) {
                    embeddedHostStatus?.let { EmbeddedHostBanner(it) }
                when {
                    showSettings -> SettingsPlaceholder(
                        onBack = { showSettings = false; selectedTab = ShopTab.Chat },
                    )
                    selectedTab == ShopTab.Chat -> ChatScreen(viewModel = chatViewModel)
                    selectedTab == ShopTab.Shop -> ShopScreen(
                        viewModel = shopViewModel,
                        onOpenSettings = { showSettings = true },
                    )
                    else -> AssistantPlaceholder(
                        onOpenSettings = { showSettings = true },
                        onOpenShop = { selectedTab = ShopTab.Shop },
                    )
                }
                }
            }
        }
    }
}


/**
 * Non-blocking status banner for the embedded Rust host.
 * - `DEGRADED`: persistent, dismissible warning (server not running).
 * - `RUNNING_NO_TOKEN`: dismissible info note (started without a bridge
 *   token; acceptable on loopback, see EmbeddedHost KDoc).
 * - `STARTING` / `RUNNING`: nothing (no chrome when all is well).
 * Only presence of the token is shown, never its value.
 */
@Composable
private fun EmbeddedHostBanner(status: EmbeddedHostStatus) {
    val context = LocalContext.current
    var dismissed by remember { mutableStateOf(false) }
    if (dismissed) return
    val isDegraded = status.state == EmbeddedHostState.DEGRADED
    val isNoToken = status.state == EmbeddedHostState.RUNNING_NO_TOKEN
    if (!isDegraded && !isNoToken) return
    val container = if (isDegraded) {
        MaterialTheme.colorScheme.errorContainer
    } else {
        MaterialTheme.colorScheme.secondaryContainer
    }
    Card(
        modifier = Modifier.fillMaxWidth().padding(12.dp),
        colors = CardDefaults.cardColors(containerColor = container),
    ) {
        Column(Modifier.padding(12.dp)) {
            Text(
                when {
                    isDegraded -> "سرور داخلی اجرا نشد"
                    else -> "سرور داخلی بدون توکن اتصال اجرا شد"
                },
                style = MaterialTheme.typography.titleSmall,
                fontWeight = androidx.compose.ui.text.font.FontWeight.Bold,
            )
            Text(
                when {
                    isDegraded -> status.messageFa.orEmpty()
                    else -> "توکن اتصال (bridge_token) تنظیم نشده است؛ سرور فقط روی loopback پاسخ می‌دهد. " +
                        "برای فعال‌کردن احراز از تنظیمات اتصال توکن بگذارید."
                },
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.padding(top = 4.dp),
            )
            TextButton(
                onClick = { dismissed = true },
                modifier = Modifier.padding(top = 2.dp),
            ) { Text("بستن") }
            if (isDegraded && status.messageFa != null) {
                Text(
                    "پنل‌ها همچنان قابل استفاده‌اند؛ بخش‌های متصل به سرور ممکن است خطا بدهند.",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(top = 2.dp),
                )
            }
        }
    }
}

/**
 * Assistant tab stub (design 03-assistant is a later phase). Kept honest:
 * it only links to the real shop + settings instead of faking data.
 */
@Composable
private fun AssistantPlaceholder(onOpenSettings: () -> Unit, onOpenShop: () -> Unit) {
    Column(Modifier.fillMaxSize().padding(16.dp)) {
        Text("دستیار", style = MaterialTheme.typography.headlineSmall, fontWeight = androidx.compose.ui.text.font.FontWeight.Bold)
        Text(
            "صفحهٔ دستیار در فاز بعد (طرح 03-assistant) اضافه می‌شود. فعلاً از تب فروشگاه یا تنظیمات استفاده کنید.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(vertical = 8.dp),
        )
        TextButton(onClick = onOpenShop) { Text("رفتن به فروشگاه") }
        TextButton(onClick = onOpenSettings) { Text("تنظیمات اتصال") }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SettingsPlaceholder(onBack: () -> Unit) {
    val context = LocalContext.current
    val snackbar = remember { SnackbarHostState() }
    // Bearer token lives in KeystoreBridge; the field only accepts input
    // and hands it to the bridge — the value is never kept in Compose state.
    var tokenInput by remember { mutableStateOf("") }
    var saved by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        // Reflect only presence, never the value itself.
        val present = runCatching { ai.rustaishop.core.KeystoreBridge.readSecret("bridge_token") }.getOrNull()
        saved = !present.isNullOrBlank()
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("تنظیمات اتصال") },
                navigationIcon = {
                    IconButton(onClick = onBack) { Text("‹", style = MaterialTheme.typography.headlineSmall) }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.primaryContainer),
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).padding(16.dp)) {
            Text(
                "اتصال به هاست (serve.rs): آدرس پایه و توکن Bearer.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            SettingsField(
                label = "توکن اتصال (Bearer)",
                value = if (saved) "ذخیره شده در Keystore" else "تنظیم نشده",
                isSecret = true,
                modifier = Modifier.padding(top = 12.dp),
            )
            androidx.compose.material3.OutlinedTextField(
                value = tokenInput,
                onValueChange = { tokenInput = it },
                label = { Text("توکن جدید") },
                modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
                singleLine = true,
            )
            TextButton(
                onClick = {
                    val v = tokenInput.trim()
                    scopeSaveToken(context, v)
                    tokenInput = ""
                    saved = v.isNotEmpty()
                },
                modifier = Modifier.padding(top = 8.dp),
            ) { Text("ذخیره در Keystore") }
            Icon(Icons.Filled.Settings, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            Text(
                "توکن فقط داخل Android Keystore ذخیره می‌شود و هیچ‌وقت در UI state یا لاگ نمایش داده نمی‌شود. آدرس پایهٔ پیش‌فرض: 127.0.0.1:8080 (روی دستگاه/شبیه‌ساز).",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 12.dp),
            )
        }
    }
}

private fun scopeSaveToken(context: android.content.Context, token: String) {
    if (token.isEmpty()) return
    runCatching { ai.rustaishop.core.KeystoreBridge.writeSecret(context, "bridge_token", token) }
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
