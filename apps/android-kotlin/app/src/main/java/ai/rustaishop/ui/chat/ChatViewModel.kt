package ai.rustaishop.ui.chat

import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.ChatMessage
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.Call

data class ToolStepUi(
    val id: String,
    val toolName: String,
    val statusLabel: String,
    val isDone: Boolean = true,
)

data class ChatMessageUi(
    val id: String,
    val role: String, // "user" | "assistant" | "error"
    val text: String,
    val steps: List<ToolStepUi> = emptyList(),
    val isStreaming: Boolean = false,
)

data class ChatUiState(
    val messages: List<ChatMessageUi> = emptyList(),
    val composerText: String = "",
    val isStreaming: Boolean = false,
    val selectedModelId: String? = null,
    val models: List<String> = emptyList(),
    val modelsErrorFa: String? = null,
    val sessionId: String = "default",
    val sessionTitle: String = "نشست پیش‌فرض",
    /** Pending approval card (agent write tools). Token never in logs/UI text beyond this field. */
    val pendingApproval: PendingApproval? = null,
    val errorFa: String? = null,
) {
    val selectedModelLabel: String get() = selectedModelId ?: "مدل پیش‌فرض"
}

data class PendingApproval(
    val tool: String,
    val input: kotlinx.serialization.json.JsonElement,
    val token: String,
    val summaryFa: String,
    val argHashShort: String,
)

class ChatViewModel(
    private val client: ApiClient,
    private val agentRunner: (task: String, sessionId: String, onSteps: (List<ToolStepUi>) -> Unit) -> Unit,
) : ViewModel() {

    private val _state = MutableStateFlow(ChatUiState())
    val state: StateFlow<ChatUiState> = _state.asStateFlow()

    private var streamJob: Job? = null
    private var streamCall: Call? = null
    private var nextId: Long = 1

    /**
     * The visible thread of every session this process has opened.
     * Switching sessions stashes the current thread and restores the
     * target's, so نشست عوض کردن no longer wipes the conversation.
     * (The agent plugin separately persists `agent:session:<id>` for its
     * own resume; this map is only what the UI renders.)
     */
    private val sessionMessages = mutableMapOf<String, List<ChatMessageUi>>()

    init {
        loadModels()
    }

    fun onComposerChange(text: String) {
        _state.update { it.copy(composerText = text, errorFa = null) }
    }

    fun selectModel(id: String) {
        _state.update { it.copy(selectedModelId = id, modelsErrorFa = null) }
    }

    fun startNewSession(title: String = "گفتگوی تازه") {
        stop()
        stashCurrentMessages()
        val id = "s-${System.currentTimeMillis()}"
        _state.update {
            it.copy(sessionId = id, sessionTitle = title, messages = emptyList(), errorFa = null, pendingApproval = null)
        }
    }

    fun selectSession(id: String, title: String) {
        // The agent plugin persists the conversation (`agent:session:<id>`)
        // so `agent.run` resumes it server-side; the shell keeps its own
        // per-session thread here so switching back restores what was shown.
        stop()
        stashCurrentMessages()
        _state.update {
            it.copy(
                sessionId = id,
                sessionTitle = title,
                messages = sessionMessages[id] ?: emptyList(),
                errorFa = null,
                pendingApproval = null,
            )
        }
    }

    /** A rename in the drawer must reach the chat title when it is active. */
    fun renameSession(id: String, title: String) {
        _state.update { if (it.sessionId == id) it.copy(sessionTitle = title) else it }
    }

    private fun stashCurrentMessages() {
        val st = _state.value
        sessionMessages[st.sessionId] = st.messages
    }

    fun send() {
        val current = _state.value
        val text = current.composerText.trim()
        if (text.isEmpty() || current.isStreaming) return
        val userId = nextMsgId()
        val assistantId = nextMsgId()
        _state.update { st ->
            st.copy(
                composerText = "",
                isStreaming = true,
                errorFa = null,
                messages = st.messages + ChatMessageUi(userId, "user", text) +
                    ChatMessageUi(assistantId, "assistant", "", isStreaming = true),
            )
        }
        val history = current.messages
            .filter { it.role == "user" || it.role == "assistant" }
            .filter { it.text.isNotBlank() }
            .map { ChatMessage(role = it.role, content = kotlinx.serialization.json.JsonPrimitive(it.text)) } +
            listOf(ChatMessage.user(text))
        val model = current.selectedModelId

        streamJob = viewModelScope.launch {
            // The agent loop produces ToolSteps; the plain chat completion
            // produces the answer. We drive both: agent steps update the
            // chips above the bubble, chat stream fills the bubble text.
            val call = client.chatStream(
                messages = history,
                model = model,
                onDelta = { delta ->
                    _state.update { st ->
                        st.copy(messages = st.messages.map { m ->
                            if (m.id == assistantId) m.copy(text = m.text + delta) else m
                        })
                    }
                },
                onDone = { finalText, _ ->
                    _state.update { st ->
                        st.copy(
                            isStreaming = false,
                            messages = st.messages.map { m ->
                                if (m.id == assistantId) m.copy(text = finalText.ifBlank { m.text }, isStreaming = false) else m
                            },
                        )
                    }
                },
                onError = { msgFa ->
                    _state.update { st ->
                        st.copy(
                            isStreaming = false,
                            errorFa = msgFa,
                            messages = st.messages.map { m ->
                                if (m.id == assistantId) m.copy(text = if (m.text.isBlank()) msgFa else m.text, isStreaming = false, role = if (m.text.isBlank()) "error" else m.role) else m
                            },
                        )
                    }
                },
            )
            streamCall = call
            // Kick the agent loop for step chips in the background; its
            // answer is not duplicated into the bubble (chat already did).
            runCatching {
                agentRunner(text, current.sessionId) { steps ->
                    _state.update { st ->
                        st.copy(messages = st.messages.map { m ->
                            if (m.id == assistantId) m.copy(steps = steps) else m
                        })
                    }
                }
            }
        }
    }

    fun stop() {
        streamCall?.cancel()
        streamCall = null
        streamJob?.cancel()
        streamJob = null
        _state.update { st ->
            st.copy(
                isStreaming = false,
                messages = st.messages.map { m -> if (m.isStreaming) m.copy(isStreaming = false) else m },
            )
        }
    }

    /** Approve a pending write: confirm step of the two-step gate. */
    fun approvePending() {
        val pending = _state.value.pendingApproval ?: return
        _state.update { it.copy(pendingApproval = null) }
        viewModelScope.launch {
            // Delegated to the host callback via the injected runner seam:
            // the generic /call confirm is ShopViewModel's job; for chat,
            // re-run the agent turn so the model sees the approval result.
            runCatching { agentRunner("تأیید شد: ${pending.tool}", _state.value.sessionId) { _ -> } }
            _state.update { st ->
                st.copy(messages = st.messages + ChatMessageUi(nextMsgId(), "assistant", "عملیات «${pending.tool}» تأیید و ارسال شد."))
            }
        }
    }

    fun rejectPending() {
        val pending = _state.value.pendingApproval ?: return
        _state.update { st ->
            st.copy(
                pendingApproval = null,
                messages = st.messages + ChatMessageUi(nextMsgId(), "assistant", "عملیات «${pending.tool}» توسط شما رد شد؛ چیزی اجرا نشد."),
            )
        }
    }

    fun consumeError() = _state.update { it.copy(errorFa = null) }

    fun loadModels() {
        viewModelScope.launch {
            when (val r = client.fetchModels()) {
                is CallResult.Ok -> {
                    val ids = r.value.map { it.id }
                    _state.update { st ->
                        st.copy(
                            models = ids,
                            selectedModelId = st.selectedModelId ?: ids.firstOrNull(),
                            modelsErrorFa = null,
                        )
                    }
                }
                is CallResult.Error -> _state.update { it.copy(modelsErrorFa = r.messageFa) }
                is CallResult.ApprovalRequired -> _state.update { it.copy(modelsErrorFa = "خطای غیرمنتظره در دریافت مدل‌ها.") }
            }
        }
    }

    private fun nextMsgId(): String = "m-${nextId++}"

    companion object {
        fun factory(client: ApiClient, agentRunner: (String, String, (List<ToolStepUi>) -> Unit) -> Unit): ViewModelProvider.Factory =
            object : ViewModelProvider.Factory {
                @Suppress("UNCHECKED_CAST")
                override fun <T : ViewModel> create(modelClass: Class<T>): T =
                    ChatViewModel(client, agentRunner) as T
            }
    }
}

/** Summary for an approval card from a tool + input (no secret values). */
fun summarizeToolCall(tool: String, input: kotlinx.serialization.json.JsonElement): String {
    val obj = input as? JsonObject ?: return tool
    val parts = mutableListOf<String>()
    fun str(key: String) = (obj[key] as? JsonPrimitive)?.content
    fun num(key: String) = (obj[key] as? JsonPrimitive)?.content
    when {
        tool.contains("orders") && tool.contains("update") -> {
            val id = num("id") ?: "؟"
            val status = str("status") ?: ""
            parts += "تغییر وضعیت سفارش #$id به «${orderStatusFa(status)}»"
        }
        tool.contains("products") && tool.contains("create") -> {
            parts += "ساخت محصول «${str("name") ?: "؟"}»"
            str("regular_price")?.let { parts += "قیمت $it" }
        }
        tool.contains("products") && tool.contains("update") -> {
            val id = num("id") ?: "؟"
            parts += "ویرایش محصول #$id"
            str("name")?.let { parts += it }
            str("regular_price")?.let { parts += "قیمت جدید $it" }
        }
        tool.contains("inventory") -> {
            val id = num("id") ?: "؟"
            val qty = num("quantity") ?: num("stock_quantity") ?: ""
            parts += "به‌روزرسانی موجودی محصول #$id: $qty عدد"
        }
        else -> parts += tool
    }
    return parts.joinToString(" · ")
}

fun shortHashOf(input: kotlinx.serialization.json.JsonElement): String {
    val raw = input.toString()
    var h = 0
    for (c in raw) h = h * 31 + c.code
    val hex = (h.toLong() and 0xFFFFFFFFL).toString(16).padStart(8, '0')
    return "${hex.take(4)}…${hex.takeLast(4)}"
}

fun orderStatusFa(status: String?): String = when (status?.lowercase()) {
    "pending" -> "در انتظار"
    "processing" -> "در حال رسیدگی"
    "on-hold" -> "در تعلیق"
    "completed" -> "تکمیل‌شده"
    "cancelled" -> "لغوشده"
    "refunded" -> "بازپرداخت‌شده"
    "failed" -> "ناموفق"
    else -> status ?: "نامشخص"
}
