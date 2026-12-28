package ai.rustaishop.ui.chat

import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import ai.rustaishop.core.ApiClient
import ai.rustaishop.core.CallResult
import ai.rustaishop.core.ChatMessage
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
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

class ChatViewModel(private val client: ApiClient) : ViewModel() {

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

        val sessionId = current.sessionId
        streamJob = viewModelScope.launch {
            // The agent loop is the real path: it drives the model with
            // the whole tool registry (shop, files, shell, logs), so the
            // bubble shows what the tools actually did. A plain streamed
            // completion is only the fallback for when the agent plugin
            // is not installed or refuses to run.
            val agentAnswer = runAgentTurn(text, sessionId) { steps ->
                _state.update { st ->
                    st.copy(messages = st.messages.map { m ->
                        if (m.id == assistantId) m.copy(steps = steps) else m
                    })
                }
            }
            if (agentAnswer != null) {
                _state.update { st ->
                    st.copy(
                        isStreaming = false,
                        messages = st.messages.map { m ->
                            if (m.id == assistantId) {
                                m.copy(text = agentAnswer, isStreaming = false)
                            } else m
                        },
                    )
                }
            } else {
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
            }
        }
    }

    /**
     * One `agent.run` turn through the bridge: the loop runs the model
     * with the whole tool registry and answers with its final text plus
     * the step log.
     *
     * Returns `null` only when the agent itself is unavailable (plugin
     * missing, bridge refused) — the caller then falls back to a plain
     * streamed completion. A turn that ran but never reached an answer
     * (step budget) returns a Persian note instead, so "no answer" is
     * never mistaken for "agent missing".
     */
    private suspend fun runAgentTurn(
        task: String,
        sessionId: String,
        onSteps: (List<ToolStepUi>) -> Unit,
    ): String? {
        val input = buildJsonObject {
            put("task", JsonPrimitive(task))
            put("session_id", JsonPrimitive(sessionId))
        }
        val result = try {
            client.callTool(
                tool = "agent.run",
                input = input,
                serializer = JsonElement.serializer(),
            )
        } catch (cancellation: CancellationException) {
            throw cancellation
        } catch (error: Exception) {
            return null
        }
        return when (result) {
            is CallResult.Ok -> {
                val steps = parseAgentSteps(result.value)
                if (steps.isNotEmpty()) onSteps(steps)
                val answer = (result.value as? JsonObject)
                    ?.get("answer")
                    ?.jsonPrimitive
                    ?.contentOrNull
                answer?.takeIf { it.isNotBlank() }
                    ?: "به بودجهٔ نوبت رسید؛ پاسخ نهایی داده نشد."
            }
            is CallResult.Error -> null
            is CallResult.ApprovalRequired -> null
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

    /** Approve a pending write: re-run the agent turn with the approval. */
    fun approvePending() {
        val pending = _state.value.pendingApproval ?: return
        _state.update { it.copy(pendingApproval = null) }
        val sessionId = _state.value.sessionId
        streamJob = viewModelScope.launch {
            val answer = runAgentTurn("تأیید شد: ${pending.tool}", sessionId) { _ -> }
            _state.update { st ->
                st.copy(
                    messages = st.messages + ChatMessageUi(
                        nextMsgId(),
                        "assistant",
                        answer ?: "عملیات «${pending.tool}» تأیید و ارسال شد.",
                    ),
                )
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
        fun factory(client: ApiClient): ViewModelProvider.Factory =
            object : ViewModelProvider.Factory {
                @Suppress("UNCHECKED_CAST")
                override fun <T : ViewModel> create(modelClass: Class<T>): T =
                    ChatViewModel(client) as T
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
        tool == "store.media.upload" -> parts += "بارگذاری تصویر «${str("filename") ?: "…"}»"
        tool.contains("variations") && tool.contains("generate") ->
            parts += "ساخت ترکیب‌های متغیر محصول #${num("id") ?: "؟"}"
        tool.contains("variations") && tool.contains("update") ->
            parts += "به‌روزرسانی متغیر #${num("variation_id") ?: "؟"} (موجودی ${num("stock_quantity") ?: "—"})"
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

/** The `steps` array of an `agent.run` answer, as chip rows. */
fun parseAgentSteps(root: JsonElement): List<ToolStepUi> {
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
