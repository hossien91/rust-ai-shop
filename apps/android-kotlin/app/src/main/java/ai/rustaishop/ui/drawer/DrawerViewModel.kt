package ai.rustaishop.ui.drawer

import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SessionUi(val id: String, val title: String, val subtitle: String, val isActive: Boolean)

data class PluginUi(
    val id: String,
    val name: String,
    val version: String,
    val detail: String,
    /** started / loaded / stopped / failed (from kernel registry when available). */
    val stateLabel: String,
    val enabled: Boolean,
    val provides: List<String> = emptyList(),
    val requires: List<String> = emptyList(),
)

data class DrawerUiState(
    val sessions: List<SessionUi> = emptyList(),
    val plugins: List<PluginUi> = emptyList(),
    val isLoading: Boolean = false,
    val errorFa: String? = null,
    val noticeFa: String? = null,
    val healthDetail: String? = null,
)

/**
 * Drawer state: sessions + plugins.
 *
 * The bridge has no session-list or plugin-state route today
 * (`GET /tools` lists tool names only; sessions live in the agent
 * plugin's KV). So:
 * - sessions are tracked locally (created/selected in the shell) and the
 *   server-side resume uses `agent.run` with the same `session_id`;
 * - plugins are derived from `GET /tools` tool-name prefixes, with
 *   enable/disable exposed as callbacks for the host to wire once the
 *   registry route exists. Toggle marks the plugin disabled locally
 *   (greyed) and reports a truthful notice instead of faking success.
 */
class DrawerViewModel(
    private val client: ApiClient,
    private val onTogglePlugin: (PluginUi, Boolean) -> Unit = { _, _ -> },
) : ViewModel() {

    private val _state = MutableStateFlow(DrawerUiState())
    val state: StateFlow<DrawerUiState> = _state.asStateFlow()

    private val localSessions = mutableListOf(
        SessionUi("default", "گفتگوی امروز — فروشگاه", "نشست پیش‌فرض", isActive = true),
    )

    init {
        _state.update { it.copy(sessions = localSessions.toList()) }
        refresh()
    }

    fun refresh() {
        viewModelScope.launch {
            _state.update { it.copy(isLoading = true, errorFa = null) }
            val health = client.fetchHealth()
            val healthDetail = when (health) {
                is ai.rustaishop.core.HealthResult.Connected -> "متصل"
                is ai.rustaishop.core.HealthResult.Unreachable -> health.messageFa
            }
            when (val r = client.fetchTools()) {
                is CallResult.Ok -> {
                    val grouped = groupToolsToPlugins(r.value.map { it.name })
                    _state.update { st ->
                        // Preserve local enable/disable choices across refreshes.
                        val prevEnabled = st.plugins.associate { it.id to it.enabled }
                        st.copy(
                            isLoading = false,
                            healthDetail = healthDetail,
                            plugins = grouped.map { p -> p.copy(enabled = prevEnabled[p.id] ?: p.enabled) },
                        )
                    }
                }
                is CallResult.Error -> _state.update { it.copy(isLoading = false, errorFa = r.messageFa, healthDetail = healthDetail) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(isLoading = false, errorFa = "خطای غیرمنتظره در دریافت ابزارها.", healthDetail = healthDetail) }
            }
        }
    }

    fun addSession(title: String = "گفتگوی تازه"): SessionUi {
        val id = "s-${System.currentTimeMillis()}"
        val session = SessionUi(id, title, "همین حالا", isActive = true)
        localSessions.add(0, session)
        _state.update { st ->
            st.copy(sessions = localSessions.map { if (it.id == id) it.copy(isActive = true) else it.copy(isActive = false) })
        }
        return session
    }

    fun selectSession(id: String) {
        _state.update { st ->
            st.copy(sessions = st.sessions.map { s -> s.copy(isActive = s.id == id) })
        }
    }

    fun deleteSession(id: String) {
        localSessions.removeAll { it.id == id }
        if (localSessions.isEmpty()) localSessions.add(SessionUi("default", "گفتگوی تازه", "نشست پیش‌فرض", isActive = true))
        _state.update { it.copy(sessions = localSessions.toList()) }
        _state.update { st -> st.copy(sessions = st.sessions.mapIndexed { idx, s -> s.copy(isActive = idx == 0) }) }
    }

    /** Rename a session in place; returns the renamed row (or null when blank). */
    fun renameSession(id: String, newTitle: String): SessionUi? {
        val title = newTitle.trim()
        if (title.isEmpty()) return null
        val idx = localSessions.indexOfFirst { it.id == id }
        if (idx >= 0) localSessions[idx] = localSessions[idx].copy(title = title)
        _state.update { st ->
            st.copy(sessions = st.sessions.map { if (it.id == id) it.copy(title = title) else it })
        }
        return if (idx >= 0) localSessions[idx] else null
    }

    fun togglePlugin(plugin: PluginUi) {
        val nextEnabled = !plugin.enabled
        _state.update { st ->
            st.copy(
                plugins = st.plugins.map { if (it.id == plugin.id) it.copy(enabled = nextEnabled) else it },
                noticeFa = "وضعیت «${plugin.name}» به‌صورت محلی تغییر کرد؛ برای اعمال سراسری منتظر روت رجیستری باشید.",
            )
        }
        onTogglePlugin(plugin, nextEnabled)
    }

    fun consumeMessages() = _state.update { it.copy(errorFa = null, noticeFa = null) }

    companion object {
        fun factory(client: ApiClient): ViewModelProvider.Factory = object : ViewModelProvider.Factory {
            @Suppress("UNCHECKED_CAST")
            override fun <T : ViewModel> create(modelClass: Class<T>): T = DrawerViewModel(client) as T
        }

        /** Group tool names by plugin-ish prefix (store.*, agent.*, proxy.*, …). */
        fun groupToolsToPlugins(toolNames: List<String>): List<PluginUi> {
            val known = linkedMapOf<String, PluginUi>()
            fun ensure(id: String, name: String, detail: String) {
                if (id !in known) known[id] = PluginUi(id, name, "", detail, "loaded", enabled = true)
            }
            toolNames.forEach { tool ->
                when {
                    tool.startsWith("store.") -> ensure("store-woo", "فروشگاه (store-woo)", "ابزارهای store")
                    tool.startsWith("agent.") -> ensure("agent", "Agent loop", "ابزارهای agent")
                    tool.startsWith("proxy.") || tool.startsWith("model.") -> ensure("model", "مدل (proxy/model)", "ابزارهای مدل")
                    tool.startsWith("memory.") -> ensure("agent", "Agent loop", "حافظهٔ نشست")
                    tool.startsWith("storage.") -> ensure("storage-sqlite", "SQLite storage", "ابزارهای storage")
                    tool.startsWith("hello") -> ensure("hello", "Hello tool", "ابزار نمایشی")
                    tool.startsWith("mcp") -> ensure("mcp", "MCP", "ابزارهای mcp")
                    else -> {
                        val prefix = tool.substringBefore('.')
                        ensure(prefix, prefix, "ابزار $tool")
                    }
                }
            }
            return known.values.toList()
        }
    }
}
