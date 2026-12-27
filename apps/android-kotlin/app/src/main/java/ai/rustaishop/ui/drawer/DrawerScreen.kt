package ai.rustaishop.ui.drawer

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import ai.rustaishop.ui.components.PluginRow
import ai.rustaishop.ui.components.PluginState
import ai.rustaishop.ui.components.SessionRow
import ai.rustaishop.ui.theme.ShopRed
import ai.rustaishop.ui.theme.ShopSuccess

/**
 * Proxy connection state machine (design 01-main E): idle → connecting →
 * connected/failed, toggling on every tap.
 */
enum class ProxyUiState { Idle, Connecting, Connected, Failed }

/**
 * Gradient proxy button with the connect animation from design 01-main E:
 * blue at rest, pulsing while connecting, green when connected, red on
 * failure. The state lives here — the real SOCKS5 relay (aether) is wired
 * in later, so `onToggle` drives the UI cycle only.
 */
@Composable
fun ProxyButton(
    state: ProxyUiState,
    onToggle: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val transition = rememberInfiniteTransition(label = "proxy")
    val pulse by transition.animateFloat(
        initialValue = 1f,
        targetValue = if (state == ProxyUiState.Connecting) 0.72f else 1f,
        animationSpec = infiniteRepeatable(tween(700, easing = LinearEasing), RepeatMode.Reverse),
        label = "pulse",
    )
    val spin by transition.animateFloat(
        initialValue = 0f,
        targetValue = if (state == ProxyUiState.Connecting) 360f else 0f,
        animationSpec = infiniteRepeatable(tween(800, easing = LinearEasing)),
        label = "spin",
    )
    val (bg, label) = when (state) {
        ProxyUiState.Idle -> Color(0xFF1D4ED8) to "برای اتصال بزنید"
        ProxyUiState.Connecting -> Color(0xFF1D4ED8) to "در حال اتصال به پروکسی…"
        ProxyUiState.Connected -> ShopSuccess to "متصل شد ✓"
        ProxyUiState.Failed -> ShopRed to "متصل نشد ✕"
    }
    Row(
        modifier = modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 4.dp)
            .clip(RoundedCornerShape(12.dp))
            .background(bg)
            .clickable(enabled = state != ProxyUiState.Connecting, onClick = onToggle)
            .padding(horizontal = 12.dp, vertical = 10.dp)
            .let { if (state == ProxyUiState.Connecting) it.alpha(pulse) else it },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text("🔗", modifier = Modifier.size(14.dp).let { m ->
            if (state == ProxyUiState.Connecting) m.graphicsLayer(rotationZ = spin) else m
        })
        Text("پروکسی", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.ExtraBold, color = Color.White)
        Text(label, style = MaterialTheme.typography.labelSmall, color = Color.White.copy(alpha = 0.92f), modifier = Modifier.weight(1f))
        Box(Modifier.size(10.dp).clip(CircleShape).background(Color.White))
    }
}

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
    proxyState: ProxyUiState = ProxyUiState.Idle,
    onProxyToggle: () -> Unit = {},
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    Column(
        modifier.verticalScroll(rememberScrollState()).padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        // Proxy relay button sits above the sessions (design 01-main E).
        ProxyButton(state = proxyState, onToggle = onProxyToggle)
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
