package ai.rustaishop.ui.drawer

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import ai.rustaishop.ui.components.PluginRow
import ai.rustaishop.ui.components.PluginState
import ai.rustaishop.ui.components.SessionRow

/**
 * Drawer content: sessions + plugins (design 01-main E/F).
 *
 * Sessions: local list (server resume via `agent.run` session_id).
 * Plugins: derived from `GET /tools`; enable/disable is a callback —
 * the bridge has no registry route yet, so toggling is local-only and
 * clearly labelled (see DrawerViewModel).
 */
@Composable
fun DrawerContent(
    viewModel: DrawerViewModel,
    onSessionSelected: (SessionUi) -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    Column(
        modifier.verticalScroll(rememberScrollState()).padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("نشست‌ها", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
            IconButton(onClick = { viewModel.refresh() }) {
                Icon(Icons.Filled.Refresh, contentDescription = "بازfresh")
            }
            TextButton(onClick = {
                val s = viewModel.addSession()
                onSessionSelected(s)
            }) {
                Icon(Icons.Filled.Add, contentDescription = null)
                Text("نشست جدید")
            }
        }
        state.healthDetail?.let { detail ->
            Text("وضعیت اتصال: $detail", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        if (state.isLoading) {
            Text("در حال بارگذاری…", style = MaterialTheme.typography.bodySmall)
        }
        state.errorFa?.let { msg ->
            Surface(shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.errorContainer, modifier = Modifier.fillMaxWidth()) {
                Text(msg, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onErrorContainer, modifier = Modifier.padding(10.dp))
            }
        }
        state.noticeFa?.let { msg ->
            Surface(shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.tertiaryContainer, modifier = Modifier.fillMaxWidth()) {
                Text(msg, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onTertiaryContainer, modifier = Modifier.padding(10.dp))
            }
        }
        state.sessions.forEach { session ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                SessionRow(
                    title = session.title,
                    subtitle = session.subtitle,
                    isActive = session.isActive,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        viewModel.selectSession(session.id)
                        onSessionSelected(session)
                    },
                )
                IconButton(onClick = { viewModel.deleteSession(session.id) }) {
                    Icon(Icons.Filled.Delete, contentDescription = "حذف نشست")
                }
            }
        }

        Text("پلاگین‌ها", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold, modifier = Modifier.padding(top = 6.dp))
        Text(
            "فهرست از GET /tools ساخته می‌شود. فعال/غیرفعال فعلاً محلی است (روت رجیستری در بک‌اند نیست).",
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (state.plugins.isEmpty() && !state.isLoading) {
            Text("پلاگینی از سرور نیامد؛ اتصال را بررسی کنید.", style = MaterialTheme.typography.bodySmall)
        }
        state.plugins.forEach { plugin ->
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                PluginRow(
                    name = plugin.name,
                    detail = plugin.detail,
                    state = if (plugin.enabled) PluginState.Loaded else PluginState.Stopped,
                    modifier = Modifier.weight(1f),
                )
                Switch(checked = plugin.enabled, onCheckedChange = { viewModel.togglePlugin(plugin) })
            }
            if (plugin.provides.isNotEmpty() || plugin.requires.isNotEmpty()) {
                Text(
                    buildString {
                        if (plugin.provides.isNotEmpty()) append("ارائه می‌دهد: ${plugin.provides.joinToString(", ")}")
                        if (plugin.requires.isNotEmpty()) append("  نیازمند: ${plugin.requires.joinToString(", ")}")
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(start = 12.dp),
                )
            }
        }
        Button(onClick = { viewModel.refresh() }, modifier = Modifier.fillMaxWidth()) {
            Icon(Icons.Filled.Refresh, contentDescription = null)
            Text("بازخوانی وضعیت", modifier = Modifier.padding(start = 6.dp))
        }
    }
}
