package ai.rustaishop.ui.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.PluginInfoDto
import ai.rustaishop.core.PluginsState
import ai.rustaishop.ui.theme.ShopLine
import ai.rustaishop.ui.theme.ShopMuted
import ai.rustaishop.ui.theme.ShopPrimaryDark
import kotlinx.coroutines.launch

/**
 * Frame C of `design/screens/04-settings-quick.html`: the plugins sub-page.
 *
 * Every installed bundle is listed with its real state — `loaded`,
 * `disabled` or `failed` with the load error — plus enable/disable and
 * uninstall actions. Installing from an https URL and reloading the plugins
 * directory work without rebuilding the APK: the bridge exposes
 * `POST /plugins/install`, `POST /plugins/reload`,
 * `POST /plugins/{id}/enable|disable` and `DELETE /plugins/{id}`.
 */
@Composable
fun PluginsScreen(
    client: ApiClient,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var loading by remember { mutableStateOf(true) }
    var errorFa by remember { mutableStateOf<String?>(null) }
    var plugins by remember { mutableStateOf<List<PluginInfoDto>>(emptyList()) }
    var busyId by remember { mutableStateOf<String?>(null) }
    var installing by remember { mutableStateOf(false) }
    var reloading by remember { mutableStateOf(false) }
    var installUrl by remember { mutableStateOf("") }
    var notice by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()

    suspend fun applyResult(result: CallResult<PluginsState>) {
        when (result) {
            is CallResult.Ok -> {
                plugins = result.value.plugins
                notice = null
            }
            is CallResult.Error -> notice = result.messageFa
            is CallResult.ApprovalRequired -> notice = "این عملیات به تأیید نیاز دارد."
        }
    }

    LaunchedEffect(Unit) {
        when (val result = client.plugins()) {
            is CallResult.Error -> {
                errorFa = result.messageFa
                loading = false
            }
            is CallResult.ApprovalRequired -> loading = false
            is CallResult.Ok -> {
                plugins = result.value.plugins
                loading = false
            }
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        BackRow(onBack = onBack)

        SectionRow(
            title = "پلاگین‌های نصب‌شده",
            modifier = Modifier.padding(top = 4.dp),
        ) {
            Text(
                "${plugins.size} پلاگین",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                color = ShopPrimaryDark,
            )
        }

        when {
            loading -> Column(
                Modifier.fillMaxWidth().padding(vertical = 24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) { CircularProgressIndicator() }

            errorFa != null -> Text(
                errorFa.orEmpty(),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )

            plugins.isEmpty() -> Text(
                "افزونه‌ای نصب نشده است.",
                style = MaterialTheme.typography.bodyMedium,
                color = ShopMuted,
                modifier = Modifier.padding(top = 8.dp),
            )

            else -> Column(
                Modifier.padding(top = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                plugins.forEach { plugin ->
                    PluginRow(
                        plugin = plugin,
                        busy = busyId == plugin.id,
                        onToggle = {
                            val target = !plugin.enabled
                            busyId = plugin.id
                            scope.launch {
                                applyResult(client.setPluginEnabled(plugin.id, target))
                                busyId = null
                            }
                        },
                        onUninstall = {
                            busyId = plugin.id
                            scope.launch {
                                applyResult(client.uninstallPlugin(plugin.id))
                                busyId = null
                            }
                        },
                    )
                }
            }
        }

        notice?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 8.dp),
            )
        }

        // Install by https URL: the bridge downloads the archive, verifies it
        // and hot-loads the bundle without an app rebuild.
        OutlinedTextField(
            value = installUrl,
            onValueChange = { installUrl = it },
            label = { Text("نشانی https بستهٔ پلاگین (zip یا tar.gz)") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(top = 14.dp),
        )
        PrimaryButton(
            text = if (installing) "در حال نصب…" else "＋ نصب از URL",
            modifier = Modifier.padding(top = 8.dp),
            enabled = !installing && installUrl.trim().startsWith("https://"),
            onClick = {
                val url = installUrl.trim()
                installing = true
                scope.launch {
                    val result = client.installPluginFromUrl(url)
                    applyResult(result)
                    if (result is CallResult.Ok) installUrl = ""
                    installing = false
                }
            },
        )
        OutlinedButton(
            onClick = {
                reloading = true
                scope.launch {
                    applyResult(client.reloadPlugins())
                    reloading = false
                }
            },
            enabled = !reloading,
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            shape = RoundedCornerShape(12.dp),
            border = BorderStroke(1.5.dp, ShopLine),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
        ) {
            Text(
                if (reloading) "در حال بارگذاری مجدد…" else "بارگذاری مجدد از دیسک (reload)",
                fontWeight = FontWeight.ExtraBold,
                fontSize = 12.sp,
            )
        }

        Note(
            text = "نصب، فعال/غیرفعال‌سازی و حذف پلاگین‌ها در زمان اجرا انجام می‌شود و نیازی به بیلد دوبارهٔ APK ندارد. بستهٔ خراب فقط همان پلاگین را از کار می‌اندازد و در فهرست با خطا نمایش داده می‌شود.",
            modifier = Modifier.padding(top = 14.dp),
        )
    }
}

/** One row of the plugin list (design C). */
@Composable
private fun PluginRow(
    plugin: PluginInfoDto,
    busy: Boolean,
    onToggle: () -> Unit,
    onUninstall: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surface, RoundedCornerShape(12.dp))
            .border(1.dp, ShopLine, RoundedCornerShape(12.dp))
            .padding(horizontal = 10.dp, vertical = 8.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(emojiFor(plugin.id), fontSize = 18.sp, modifier = Modifier.padding(end = 10.dp))
            Column(Modifier.weight(1f)) {
                Text(
                    if (plugin.version.isBlank()) plugin.id else "${plugin.id} · v${plugin.version}",
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                Text(
                    buildString {
                        if (plugin.roles.isNotEmpty()) {
                            append("provides: ")
                            append(plugin.roles.joinToString(", "))
                            append(" · ")
                        }
                        append("${plugin.tools.size} ابزار")
                        if (plugin.status == "loaded" && plugin.tools.isEmpty()) append(" — بررسی شود")
                        plugin.error?.takeIf { it.isNotBlank() }?.let {
                            append("\n")
                            append(it)
                        }
                    },
                    fontSize = 10.sp,
                    color = if (plugin.status == "failed") MaterialTheme.colorScheme.error else ShopMuted,
                    modifier = Modifier.padding(top = 2.dp),
                )
            }
            PillBadge(text = statusLabel(plugin), tone = statusTone(plugin))
        }
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (busy) {
                CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
            } else {
                OutlinedButton(
                    onClick = onToggle,
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(1.dp, ShopLine),
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = ShopPrimaryDark),
                ) {
                    Text(
                        if (plugin.enabled) "غیرفعال کردن" else "فعال کردن",
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.Bold,
                    )
                }
                OutlinedButton(
                    onClick = onUninstall,
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(1.dp, ShopLine),
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error),
                ) {
                    Text("حذف", fontSize = 10.5.sp, fontWeight = FontWeight.Bold)
                }
            }
        }
    }
}

private fun statusLabel(plugin: PluginInfoDto): String = when (plugin.status) {
    "loaded" -> "بارگذاری‌شده"
    "disabled" -> "غیرفعال"
    "failed" -> "ناموفق"
    else -> plugin.status.ifBlank { "نامشخص" }
}

private fun statusTone(plugin: PluginInfoDto): PillTone = when (plugin.status) {
    "loaded" -> PillTone.On
    "failed" -> PillTone.Amber
    else -> PillTone.Off
}

/** The icon each plugin's row wears in the mockup; a plug for the rest. */
private fun emojiFor(id: String): String = when (id) {
    "store-woo" -> "🛒"
    "zenproxy" -> "⚡"
    "agent" -> "🤖"
    "model-openai" -> "🤖"
    "tool-logs" -> "📋"
    "tool-system" -> "⚙️"
    else -> "🔌"
}
