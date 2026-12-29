package ai.rustaishop.core

import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.descriptors.SerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.JsonDecoder
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonEncoder
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.longOrNull

/**
 * Lenient serializers for WooCommerce REST (`wc/v3`) shapes.
 *
 * Woo returns numbers inconsistently: `id` is an integer but `total`,
 * `regular_price` etc. are numeric strings; `stock_quantity` may be null.
 * These serializers accept string | number | null and never throw, so one
 * odd field cannot break a whole list response.
 */
object LenientLongSerializer : KSerializer<Long> {
    override val descriptor: SerialDescriptor =
        PrimitiveSerialDescriptor("LenientLong", PrimitiveKind.LONG)

    override fun deserialize(decoder: Decoder): Long {
        val json = decoder as? JsonDecoder ?: return 0L
        val el = json.decodeJsonElement()
        val p = el as? JsonPrimitive ?: return 0L
        if (el is JsonNull) return 0L
        p.longOrNull?.let { return it }
        val raw = p.contentOrNull ?: return 0L
        return raw.toLongOrNull()
            ?: raw.toDoubleOrNull()?.toLong()
            ?: 0L
    }

    override fun serialize(encoder: Encoder, value: Long) {
        val jel = JsonPrimitive(value)
        (encoder as? JsonEncoder)?.encodeJsonElement(jel) ?: encoder.encodeLong(value)
    }
}

object StringOrNumberSerializer : KSerializer<String> {
    override val descriptor: SerialDescriptor =
        PrimitiveSerialDescriptor("StringOrNumber", PrimitiveKind.STRING)

    override fun deserialize(decoder: Decoder): String {
        val json = decoder as? JsonDecoder ?: return ""
        val el = json.decodeJsonElement()
        if (el is JsonNull) return ""
        val p = el as? JsonPrimitive ?: return el.toString()
        return p.contentOrNull ?: p.toString()
    }

    override fun serialize(encoder: Encoder, value: String) {
        val jel = JsonPrimitive(value)
        (encoder as? JsonEncoder)?.encodeJsonElement(jel) ?: encoder.encodeString(value)
    }
}

/**
 * A chat message (`{role, content, tool_calls?, tool_call_id?}`).
 *
 * `content` is kept as [JsonElement] because the bridge may return a
 * string, a structured parts array, or null (assistant messages that only
 * carry tool calls). Use [textContent] for the plain-text view.
 */
@Serializable
data class ChatMessage(
    val role: String = "user",
    val content: JsonElement = JsonPrimitive(""),
    @SerialName("tool_calls") val toolCalls: List<ToolCall> = emptyList(),
    @SerialName("tool_call_id") val toolCallId: String? = null,
) {
    /** Plain-text content: the string itself, or "" for structured/null. */
    val textContent: String
        get() = (content as? JsonPrimitive)?.contentOrNull.orEmpty()

    companion object {
        fun user(text: String) = ChatMessage(role = "user", content = JsonPrimitive(text))
        fun assistant(text: String) = ChatMessage(role = "assistant", content = JsonPrimitive(text))
        fun system(text: String) = ChatMessage(role = "system", content = JsonPrimitive(text))
        fun toolResult(toolCallId: String, content: String) = ChatMessage(
            role = "tool",
            content = JsonPrimitive(content),
            toolCallId = toolCallId,
        )
    }
}

/** One requested function call (OpenAI shape, as used by zenproxy/agent). */
@Serializable
data class ToolCall(
    val id: String = "",
    val type: String = "function",
    val function: FunctionCall = FunctionCall(),
)

@Serializable
data class FunctionCall(
    val name: String = "",
    val arguments: String = "{}",
) {
    /** Parsed arguments (JSON string -> JsonElement), best-effort. */
    fun parsedArguments(): JsonElement? = runCatching {
        kotlinx.serialization.json.Json.parseToJsonElement(arguments)
    }.getOrNull()
}

/** One recorded tool call inside an agent [ToolStep] (`agent.run` output). */
@Serializable
data class RecordedToolCall(
    val id: String = "",
    val name: String = "",
    val arguments: JsonElement = JsonNull,
)

/** One model round of `agent.run` (`{tool_calls: [...], results: [...]}`). */
@Serializable
data class ToolStep(
    @SerialName("tool_calls") val toolCalls: List<RecordedToolCall> = emptyList(),
    val results: List<JsonElement> = emptyList(),
)

/** The `agent.run` turn output (`{session_id, answer, stopped, steps}`). */
@Serializable
data class AgentRunOutput(
    @SerialName("session_id") val sessionId: String? = null,
    val answer: JsonElement = JsonNull,
    val stopped: String = "done",
    val steps: List<ToolStep> = emptyList(),
)

/**
 * The minted approval returned by the bridge for write tools:
 * `{"requires_approval":true,"approval":"<token>","tool":"...","input":{...},"expires_in":600}`.
 *
 * The token itself is a secret-ish single-use credential: it is only held
 * in memory by the UI layer and must never be logged.
 */
@Serializable
data class ApprovalRequest(
    @SerialName("requires_approval") val requiresApproval: Boolean = true,
    val approval: String = "",
    val tool: String = "",
    val input: JsonElement = JsonNull,
    @SerialName("expires_in") val expiresIn: Long = 600,
)

/** WooCommerce product (subset; unknown fields ignored). */
@Serializable
data class Product(
    @Serializable(with = LenientLongSerializer::class) val id: Long = 0,
    val name: String = "",
    val sku: String = "",
    val status: String = "",
    @Serializable(with = StringOrNumberSerializer::class) @SerialName("regular_price") val regularPrice: String = "",
    @Serializable(with = StringOrNumberSerializer::class) @SerialName("sale_price") val salePrice: String = "",
    @Serializable(with = StringOrNumberSerializer::class) val price: String = "",
    @Serializable(with = LenientLongSerializer::class) @SerialName("stock_quantity") val stockQuantity: Long = 0,
    @SerialName("stock_status") val stockStatus: String? = null,
    val description: String = "",
    @SerialName("short_description") val shortDescription: String = "",
    val type: String = "simple",
    /** Raw WooCommerce categories: `[{id, name, slug}]`. */
    val categories: List<JsonElement> = emptyList(),
    /** Raw WooCommerce images: `[{id, src, position}]`. */
    val images: List<JsonElement> = emptyList(),
    /** Raw WooCommerce attributes: `[{name, options, variation, visible}]`. */
    val attributes: List<JsonElement> = emptyList(),
) {
    // snake_case aliases used by the shop UI layer (identical wire names)
    val regular_price: String get() = regularPrice
    val sale_price: String get() = salePrice
    val stock_quantity: Long get() = stockQuantity
    val stock_status: String? get() = stockStatus
    val short_description: String get() = shortDescription
}

@Serializable
data class Billing(
    @SerialName("first_name") val firstName: String? = null,
    @SerialName("last_name") val lastName: String? = null,
    val phone: String? = null,
    val email: String? = null,
    val company: String? = null,
    @SerialName("address_1") val address1: String? = null,
    @SerialName("address_2") val address2: String? = null,
    val city: String? = null,
    val state: String? = null,
    val postcode: String? = null,
) {
    val first_name: String get() = firstName.orEmpty()
    val last_name: String get() = lastName.orEmpty()
    /** One-line address for the invoice: street, city, postcode. */
    val address_line: String
        get() = listOfNotNull(
            listOfNotNull(address1, address2).joinToString(" ").takeIf { it.isNotBlank() },
            listOfNotNull(city, state).joinToString("، ").takeIf { it.isNotBlank() },
            postcode?.takeIf { it.isNotBlank() },
        ).joinToString("، ")
}

/** WooCommerce order (subset; unknown fields ignored). */
@Serializable
data class Order(
    @Serializable(with = LenientLongSerializer::class) val id: Long = 0,
    val status: String = "",
    val currency: String = "",
    @Serializable(with = StringOrNumberSerializer::class) val total: String = "",
    @SerialName("date_created") val dateCreated: String? = null,
    val number: String? = null,
    val billing: Billing? = null,
    @SerialName("line_items") val lineItems: List<JsonElement> = emptyList(),
    @Serializable(with = StringOrNumberSerializer::class) @SerialName("shipping_total") val shippingTotal: String = "",
    @SerialName("shipping_lines") val shippingLines: List<JsonElement> = emptyList(),
    @SerialName("customer_note") val customerNote: String? = null,
    @SerialName("payment_method_title") val paymentMethodTitle: String? = null,
) {
    val date_created: String? get() = dateCreated
    val line_items: List<JsonElement> get() = lineItems
    val shipping_total: String get() = shippingTotal
    val shipping_lines: List<JsonElement> get() = shippingLines
    val customer_note: String? get() = customerNote
}

@Serializable
data class Category(
    @Serializable(with = LenientLongSerializer::class) val id: Long = 0,
    val name: String = "",
    val slug: String = "",
    @Serializable(with = LenientLongSerializer::class) val count: Long = 0,
)

/** One variation of a variable product (`/products/{id}/variations`). */
@Serializable
data class Variation(
    @Serializable(with = LenientLongSerializer::class) val id: Long = 0,
    @Serializable(with = StringOrNumberSerializer::class) @SerialName("regular_price") val regularPrice: String = "",
    @Serializable(with = StringOrNumberSerializer::class) @SerialName("sale_price") val salePrice: String = "",
    @Serializable(with = LenientLongSerializer::class) @SerialName("stock_quantity") val stockQuantity: Long = 0,
    @SerialName("stock_status") val stockStatus: String? = null,
    /** Raw attribute pairs: `[{name, option}]`. */
    val attributes: List<JsonElement> = emptyList(),
    /** Raw image object `{id, src}` or null. */
    val image: JsonElement? = null,
    val sku: String = "",
    val name: String = "",
) {
    val regular_price: String get() = regularPrice
    val sale_price: String get() = salePrice
    val stock_quantity: Long get() = stockQuantity
}

/**
 * One loaded plugin (`GET /tools` today; kernel registry when exposed).
 *
 * The bridge has no plugin-registry route yet: plugins are derived from
 * tool-name prefixes (see DrawerViewModel). When a registry route lands,
 * this shape maps directly onto kernel `PluginSummary`:
 * `{id, name, version, state, enabled, provides, requires, capabilities, granted}`.
 */
@Serializable
data class PluginSummary(
    val id: String = "",
    val name: String = "",
    val version: String = "",
    /** registered | loaded | started | stopped | failed */
    val state: String = "loaded",
    val enabled: Boolean = true,
    val provides: List<String> = emptyList(),
    val requires: List<String> = emptyList(),
    val capabilities: List<String> = emptyList(),
    val granted: List<String> = emptyList(),
)

/**
 * `GET /health` body (host bridge `health_route`):
 * either the plugin health `{ok, upstream, via, models, source}` or the
 * liveness fallback `{status: "ok"}`. All fields optional.
 */
@Serializable
data class HealthStatus(
    val ok: Boolean? = null,
    val status: String? = null,
    val upstream: String? = null,
    val via: String? = null,
    val models: Int? = null,
    val source: String? = null,
    val error: String? = null,
) {
    /** Healthy when `ok == true` or the liveness probe answered `status: ok`. */
    val isHealthy: Boolean get() = ok == true || status == "ok"
}

/** One entry of `GET /v1/models` (`data[]`, OpenAI list shape). */
@Serializable
data class ModelInfo(
    val id: String = "",
    @SerialName("object") val kind: String? = null,
    val created: Long? = null,
    @SerialName("owned_by") val ownedBy: String? = null,
)

/** Token usage (`usage` object of a chat completion). */
@Serializable
data class Usage(
    @SerialName("prompt_tokens") val promptTokens: Int = 0,
    @SerialName("completion_tokens") val completionTokens: Int = 0,
    @SerialName("total_tokens") val totalTokens: Int = 0,
)

/** Tool definition (`GET /tools` entry; `writes` set by the bridge for gated tools). */
@Serializable
data class ToolInfo(
    val name: String = "",
    val description: String = "",
    @SerialName("input_schema") val inputSchema: JsonElement? = null,
    val writes: Boolean = false,
)

/** One structured entry from `logs.read` — the host's JSONL log. */
@Serializable
data class LogEntryDto(
    val level: String? = null,
    val message: String? = null,
    val timestamp: String? = null,
)

/**
 * `GET /providers`: the provider choice, plus the plugins that can take
 * each role.
 *
 * [selection] is `role → plugin id` (only roles with a saved choice appear);
 * [roles] is `role → every loaded plugin providing it` — exactly the choice
 * a picker renders.
 */
@Serializable
data class ProvidersState(
    val selection: Map<String, String> = emptyMap(),
    val roles: Map<String, List<String>> = emptyMap(),
)

/**
 * One installed plugin, as `GET /plugins` reports it.
 *
 * [status] is `loaded`, `disabled` or `failed`; [roles] is what it provides
 * (from `plugin.toml`'s `provides`) and [tools] is what it actually answers
 * to — so a bundle that loaded but exposes no tools is visible on the page
 * instead of silently missing, and a broken bundle carries [error].
 */
@Serializable
data class PluginInfoDto(
    val id: String = "",
    val version: String = "",
    val enabled: Boolean = false,
    val loaded: Boolean = false,
    val status: String = "",
    val roles: List<String> = emptyList(),
    val tools: List<String> = emptyList(),
    val error: String? = null,
)

/** `GET /plugins`: every installed plugin, loaded, disabled or failed. */
@Serializable
data class PluginsState(
    val plugins: List<PluginInfoDto> = emptyList(),
)

/**
 * One plugin offered by the runtime catalog (`catalog.json`, published with
 * the rolling `plugins` release).
 *
 * [url] is the https location of the `<id>.zip` bundle and [sha256] pins the
 * archive bytes: the shell passes both to `POST /plugins/install`, and the
 * host refuses a download whose digest differs before unpacking it. [roles]
 * and [requires] come from the plugin's `provides` / `requires` tables.
 */
@Serializable
data class PluginCatalogEntryDto(
    val id: String = "",
    val name: String = "",
    val version: String = "",
    val roles: List<String> = emptyList(),
    val requires: List<String> = emptyList(),
    val size: Long = 0,
    val sha256: String = "",
    val url: String = "",
)

/** `catalog.json`: the plugins a fresh install can add at runtime. */
@Serializable
data class PluginCatalogState(
    val schema: Int = 1,
    val plugins: List<PluginCatalogEntryDto> = emptyList(),
)
