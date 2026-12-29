package ai.rustaishop.core

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.builtins.serializer
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.Call
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.ResponseBody
import java.io.IOException
import java.net.ConnectException
import java.net.SocketTimeoutException
import java.net.URI
import java.util.concurrent.TimeUnit

/**
 * Client for the rust-ai-shop HTTP bridge (`crates/host/src/serve.rs`).
 *
 * Routes actually served by the bridge (plus plugin routes from
 * `plugins/store-woo/plugin.toml`):
 * - GET  /live                  (no auth; process liveness, no plugin call)
 * - GET  /health                (no auth; plugin upstream health)
 * - GET  /tools                  (Bearer)
 * - GET  /access                 (Bearer; composer access mode; PUT switches it)
 * - GET  /usage                  (Bearer; cumulative token counters)
 * - POST /call                   (Bearer; write tools need the two-step
 *                                 approval gate: mint -> confirm, 10 min TTL)
 * - GET  /v1/models              (Bearer)
 * - POST /v1/chat/completions    (Bearer; OpenAI-shaped; `stream:true`
 *                                 yields `text/event-stream` SSE frames)
 * - GET  /plugins                (Bearer; installed plugins + status)
 * - POST /plugins/install, POST /plugins/reload,
 *   POST /plugins/{id}/enable|disable, DELETE /plugins/{id}
 *                                 (Bearer; runtime plugin management, no APK rebuild)
 * - GET|POST|PUT|DELETE /products, /products/{id}, /orders, /orders/{id},
 *   /inventory/{id}, /categories  (store-woo plugin routes; writes gated)
 *
 * No plugin bundle is baked into the APK. The shell fetches the catalog
 * ([DEFAULT_PLUGIN_CATALOG_URL], or a URL the user enters) itself and installs
 * an entry through `POST /plugins/install`, passing the entry's `sha256` so
 * the host verifies the archive before unpacking it.
 *
 * The bearer token and the shop credentials live in the Android Keystore
 * (see `KeystoreBridge`); they are never written to UI state or logs.
 * This client only holds the token in memory for the request header.
 *
 * Base URL: defaults to [DEFAULT_BASE_URL] (`http://127.0.0.1:8080`, local
 * dev). The user can change it in Settings; see [validateBaseUrl] — remote
 * hosts must be HTTPS (enforced at settings-save time, and cleartext to
 * non-loopback hosts is blocked by the network security config).
 */
class ApiClient(
    private val baseUrl: String = DEFAULT_BASE_URL,
    private val tokenProvider: () -> String? = { null },
    private val okHttp: OkHttpClient? = null,
) {
    private val client: OkHttpClient = okHttp ?: OkHttpClient.Builder()
        .connectTimeout(15, TimeUnit.SECONDS)
        .readTimeout(90, TimeUnit.SECONDS)
        .writeTimeout(30, TimeUnit.SECONDS)
        .build()

    private val json = Json {
        ignoreUnknownKeys = true
        isLenient = true
        coerceInputValues = true
    }

    fun baseUrl(): String = baseUrl

    // ------------------------------------------------------------------
    // Generic /call
    // ------------------------------------------------------------------

    /**
     * One `POST /call` round-trip. For write tools called without
     * [approvalToken] the server mints a token and runs nothing; the
     * result is [CallResult.ApprovalRequired] for the UI approval card.
     * Confirm via [confirmApproved] with the exact same input.
     */
    suspend fun <T> call(
        tool: String,
        input: JsonElement,
        serializer: KSerializer<T>,
        approvalToken: String? = null,
        /** Pin the call to one plugin instead of whichever one owns the tool. */
        plugin: String? = null,
    ): CallResult<T> = withContext(Dispatchers.IO) {
        val body = buildJsonObject {
            put("tool", tool)
            put("input", input)
            if (approvalToken != null) put("approval", approvalToken)
            if (plugin != null) put("plugin", plugin)
        }
        val request = authedRequest("/call").post(body.toString().toRequestBody(JSON_MEDIA)).build()
        try {
            client.newCall(request).execute().use { resp ->
                decodeCallResponse(tool, resp, serializer)
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /** Back-compat alias used by the shop/chat view models. */
    suspend fun <T> callTool(
        tool: String,
        input: JsonElement,
        serializer: KSerializer<T>,
        approvalToken: String? = null,
        plugin: String? = null,
    ): CallResult<T> = call(tool, input, serializer, approvalToken, plugin)

    /**
     * Step 1 of the two-step gate: call a write tool without `approval`.
     * Returns [CallResult.ApprovalRequired] holding the minted token.
     */
    suspend fun mintApproval(tool: String, input: JsonElement): CallResult<Unit> =
        withContext(Dispatchers.IO) {
            val body = buildJsonObject {
                put("tool", tool)
                put("input", input)
            }
            val request = authedRequest("/call").post(body.toString().toRequestBody(JSON_MEDIA)).build()
            try {
                client.newCall(request).execute().use { resp ->
                    val text = resp.body?.string().orEmpty()
                    val root = resp.parseJsonOrNull(text)
                    when {
                        resp.code in 200..299 && root?.get("requires_approval")?.jsonPrimitive?.booleanOrNull == true -> {
                            val token = root["approval"]?.jsonPrimitive?.contentOrNull
                            if (token.isNullOrBlank()) {
                                CallResult.Error(ApiError.MissingApprovalToken)
                            } else {
                                CallResult.ApprovalRequired(
                                    ApprovalRequest(
                                        requiresApproval = true,
                                        approval = token,
                                        tool = tool,
                                        input = input,
                                        expiresIn = root["expires_in"]?.jsonPrimitive?.intOrNull?.toLong() ?: 600,
                                    ),
                                )
                            }
                        }
                        resp.code in 200..299 -> CallResult.Error(
                            ApiError.Server(200, "سرور برای عملیات نوشتاری کارت تأیید صادر نکرد؛ دوباره تلاش کنید."),
                        )
                        else -> CallResult.Error(httpError(resp.code, root?.errorText()))
                    }
                }
            } catch (e: IOException) {
                CallResult.Error(ApiError.Network(e.toUserMessage()))
            }
        }

    /** Step 2 of the gate: execute the minted call exactly once. */
    suspend fun <T> confirmApproved(
        tool: String,
        input: JsonElement,
        approvalToken: String,
        serializer: KSerializer<T>,
    ): CallResult<T> = call(tool, input, serializer, approvalToken)

    suspend fun <T> confirmApproved(
        request: ApprovalRequest,
        serializer: KSerializer<T>,
    ): CallResult<T> = call(request.tool, request.input, serializer, request.approval)

    /** Convenience: mint + confirm in one call (for tests/scripts, not UI cards). */
    suspend fun <T> callWithApproval(
        tool: String,
        input: JsonElement,
        serializer: KSerializer<T>,
    ): CallResult<T> = when (val minted = mintApproval(tool, input)) {
        is CallResult.ApprovalRequired -> confirmApproved(minted.request, serializer)
        is CallResult.Ok -> CallResult.Error(ApiError.Server(200, "توکن تأیید دریافت نشد."))
        is CallResult.Error -> minted
    }

    // ------------------------------------------------------------------
    // health / tools / models
    // ------------------------------------------------------------------

    /** `GET /health` (no auth). */
    suspend fun health(): CallResult<HealthStatus> = withContext(Dispatchers.IO) {
        val request = Request.Builder().url("$baseUrl/health").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code in 200..299) {
                    val status: HealthStatus = runCatching {
                        json.decodeFromJsonElement(HealthStatus.serializer(), root ?: JsonObject(emptyMap()))
                    }.getOrDefault(HealthStatus(status = "ok"))
                    CallResult.Ok(status)
                } else {
                    // 503 from health_route = plugin unhealthy: still a body.
                    val status: HealthStatus? = runCatching {
                        root?.let { json.decodeFromJsonElement(HealthStatus.serializer(), it) }
                    }.getOrNull()
                    if (status != null) CallResult.Ok(status) else CallResult.Error(httpError(resp.code, root?.errorText()))
                }
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /** Back-compat: health as the UI's Connected/Unreachable union. */
    suspend fun fetchHealth(): HealthResult = when (val r = health()) {
        is CallResult.Ok -> HealthResult.Connected(ok = r.value.isHealthy, detail = r.value.upstream ?: r.value.status)
        is CallResult.Error -> HealthResult.Unreachable(r.error.messageFa)
        is CallResult.ApprovalRequired -> HealthResult.Unreachable("خطای غیرمنتظره در دریافت وضعیت سرور.")
    }

    /** `GET /tools` (Bearer). Entries carry `writes: true` for gated tools. */
    suspend fun tools(): CallResult<List<ToolInfo>> = withContext(Dispatchers.IO) {
        val request = authedRequest("/tools").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                val arr = root?.get("tools") as? JsonArray ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ سرور نامعتبر است."))
                val tools = arr.mapNotNull { el ->
                    val obj = el as? JsonObject ?: return@mapNotNull null
                    val name = obj["name"]?.jsonPrimitive?.contentOrNull ?: return@mapNotNull null
                    ToolInfo(
                        name = name,
                        description = obj["description"]?.jsonPrimitive?.contentOrNull.orEmpty(),
                        inputSchema = obj["input_schema"],
                        writes = obj["writes"]?.jsonPrimitive?.booleanOrNull == true,
                    )
                }
                CallResult.Ok(tools)
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    suspend fun fetchTools(): CallResult<List<ToolInfo>> = tools()

    /** `GET /v1/models` (Bearer): OpenAI list shape `{object, data:[{id,...}]}`. */
    suspend fun models(): CallResult<List<ModelInfo>> = withContext(Dispatchers.IO) {
        val request = authedRequest("/v1/models").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                val data = root?.get("data") as? JsonArray
                val models = data?.mapNotNull { el ->
                    val obj = el as? JsonObject ?: return@mapNotNull null
                    val id = obj["id"]?.jsonPrimitive?.contentOrNull ?: return@mapNotNull null
                    ModelInfo(
                        id = id,
                        kind = obj["object"]?.jsonPrimitive?.contentOrNull,
                        created = obj["created"]?.jsonPrimitive?.intOrNull?.toLong(),
                        ownedBy = obj["owned_by"]?.jsonPrimitive?.contentOrNull,
                    )
                }.orEmpty()
                CallResult.Ok(models)
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    suspend fun fetchModels(): CallResult<List<ModelInfo>> = models()

    /**
     * `GET /logs?limit=N` — the host's structured log, served by the
     * `tool-logs` plugin through its registered route, i.e. the same
     * `try_plugin_route` path as `/products/{id}`.
     *
     * [CallResult.Error] also covers "no route for GET /logs", which is what
     * the UI shows when the bundle is not shipped.
     */
    suspend fun logs(limit: Int = 100): CallResult<List<LogEntryDto>> = withContext(Dispatchers.IO) {
        val request = authedRequest("/logs?limit=$limit").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) {
                    return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                }
                val result = root?.get("result")
                    ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                // `logs.read` answers {"entries": [...]} — one wrapper object
                // so the shape can grow. A bare array is accepted too, so
                // neither shape can turn into "پاسخ نامعتبر".
                val array: JsonArray = when (result) {
                    is JsonArray -> result
                    is JsonObject -> result["entries"] as? JsonArray
                        ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                    else -> return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                }
                CallResult.Ok(json.decodeFromJsonElement(ListSerializer(LogEntryDto.serializer()), array))
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /**
     * `GET /providers` — which plugin owns each role, plus every loaded
     * plugin that can take it. This calls no plugin, so it answers before
     * any provider is configured.
     */
    suspend fun providers(): CallResult<ProvidersState> = withContext(Dispatchers.IO) {
        val request = authedRequest("/providers").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) {
                    return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                }
                val result = root?.get("result")
                    ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                CallResult.Ok(json.decodeFromJsonElement(ProvidersState.serializer(), result))
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /**
     * `PUT /providers` — make [plugin] the provider for [role] and persist
     * the choice. The host refuses a plugin that is not loaded or does not
     * offer the role, so a refusal here is a real answer, not a formality.
     */
    suspend fun selectProvider(role: String, plugin: String): CallResult<ProvidersState> =
        withContext(Dispatchers.IO) {
            val body = buildJsonObject {
                put("role", role)
                put("plugin", plugin)
            }
            val request = authedRequest("/providers")
                .put(body.toString().toRequestBody(JSON_MEDIA))
                .build()
            try {
                client.newCall(request).execute().use { resp ->
                    val text = resp.body?.string().orEmpty()
                    val root = resp.parseJsonOrNull(text)
                    if (resp.code !in 200..299) {
                        return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                    }
                    val result = root?.get("result")
                        ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                    CallResult.Ok(json.decodeFromJsonElement(ProvidersState.serializer(), result))
                }
            } catch (e: IOException) {
                CallResult.Error(ApiError.Network(e.toUserMessage()))
            }
        }

    /**
     * `GET /plugins` — every installed plugin with its status (`loaded`,
     * `disabled` or `failed`), the roles it provides and the tools it
     * answers to.
     */
    suspend fun plugins(): CallResult<PluginsState> = withContext(Dispatchers.IO) {
        val request = authedRequest("/plugins").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) {
                    return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                }
                val result = root?.get("result")
                    ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                CallResult.Ok(json.decodeFromJsonElement(PluginsState.serializer(), result))
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /**
     * Fetch the runtime plugin catalog from [url] — the shell's own discovery
     * request, so the bearer token and the bridge are not involved. The
     * default is [DEFAULT_PLUGIN_CATALOG_URL]; the Plugins screen lets the
     * user point it at another https URL.
     *
     * `catalog.json` is `{"schema":1,"plugins":[...]}`; a bare array is
     * accepted too so a hand-written catalog does not turn into "invalid
     * response" just for omitting the wrapper object.
     */
    suspend fun pluginCatalog(
        url: String = DEFAULT_PLUGIN_CATALOG_URL,
    ): CallResult<PluginCatalogState> = withContext(Dispatchers.IO) {
        val target = url.trim()
        validateBaseUrl(target)?.let { message ->
            return@withContext CallResult.Error(ApiError.Network(message))
        }
        val request = Request.Builder().url(target).get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = runCatching { json.parseToJsonElement(text) }
                    .getOrNull()
                    ?.let { element ->
                        when (element) {
                            is JsonArray, is JsonObject -> element
                            else -> null
                        }
                    }
                if (resp.code !in 200..299) {
                    val serverError = (root as? JsonObject)?.errorText()
                    return@use CallResult.Error(httpError(resp.code, serverError))
                }
                val element: JsonElement = when (root) {
                    is JsonArray -> JsonObject(mapOf("plugins" to root))
                    is JsonObject -> (root["result"] as? JsonObject) ?: root
                    else -> return@use CallResult.Error(
                        ApiError.InvalidResponse("پاسخ نامعتبر از کاتالوگ."),
                    )
                }
                val catalog = try {
                    json.decodeFromJsonElement(PluginCatalogState.serializer(), element)
                } catch (e: Exception) {
                    return@use CallResult.Error(
                        ApiError.InvalidResponse("پاسخ نامعتبر از کاتالوگ."),
                    )
                }
                CallResult.Ok(catalog)
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /**
     * `POST /plugins/install` — install or update a bundle from an https
     * URL. Returns the refreshed plugin list. When [sha256] is given the host
     * refuses the download unless the archive bytes hash to it.
     */
    suspend fun installPluginFromUrl(
        url: String,
        overwrite: Boolean = false,
        sha256: String? = null,
    ): CallResult<PluginsState> {
        val body = buildJsonObject {
            put("url", url)
            put("overwrite", overwrite)
            sha256?.takeIf { it.isNotBlank() }?.let { put("sha256", it) }
        }
        return pluginMutation("/plugins/install", "POST", body.toString())
    }

    /** `POST /plugins/reload` — re-scan the plugins directory without a restart. */
    suspend fun reloadPlugins(): CallResult<PluginsState> =
        pluginMutation("/plugins/reload", "POST", "{}")

    /** `POST /plugins/{id}/enable` or `/disable` — persisted and hot-reloaded. */
    suspend fun setPluginEnabled(id: String, enabled: Boolean): CallResult<PluginsState> =
        pluginMutation("/plugins/$id/${if (enabled) "enable" else "disable"}", "POST", "{}")

    /** `DELETE /plugins/{id}` — back up (when versioned) and remove a plugin. */
    suspend fun uninstallPlugin(id: String): CallResult<PluginsState> =
        pluginMutation("/plugins/$id", "DELETE", null)

    /** Shared request/response handling for the `/plugins/...` mutations. */
    private suspend fun pluginMutation(
        path: String,
        method: String,
        body: String?,
    ): CallResult<PluginsState> = withContext(Dispatchers.IO) {
        val builder = authedRequest(path)
        val request = when (method) {
            "DELETE" -> builder.delete().build()
            else -> builder.post((body ?: "{}").toRequestBody(JSON_MEDIA)).build()
        }
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) {
                    return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                }
                val result = root?.get("result")
                    ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                CallResult.Ok(json.decodeFromJsonElement(PluginsState.serializer(), result))
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    // ------------------------------------------------------------------
    // access mode / usage (composer popovers)
    // ------------------------------------------------------------------

    /**
     * `GET /access` — the mode the composer's دسترسی popover shows:
     * `ask` (confirm every write), `full` (all tools) or `readonly`.
     * The host owns the value; this client only reads it.
     */
    suspend fun access(): CallResult<AccessState> = withContext(Dispatchers.IO) {
        val request = authedRequest("/access").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) {
                    return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                }
                val result = root?.get("result")
                    ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                CallResult.Ok(json.decodeFromJsonElement(AccessState.serializer(), result))
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /**
     * `PUT /access` — switch the mode to one of `full` / `readonly` /
     * `ask`. The host answers 400 for anything else, which surfaces as
     * [CallResult.Error] (the caller keeps the previous mode).
     */
    suspend fun setAccess(mode: String): CallResult<AccessState> =
        withContext(Dispatchers.IO) {
            val body = buildJsonObject {
                put("mode", mode)
            }
            val request = authedRequest("/access")
                .put(body.toString().toRequestBody(JSON_MEDIA))
                .build()
            try {
                client.newCall(request).execute().use { resp ->
                    val text = resp.body?.string().orEmpty()
                    val root = resp.parseJsonOrNull(text)
                    if (resp.code !in 200..299) {
                        return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                    }
                    val result = root?.get("result")
                        ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                    CallResult.Ok(json.decodeFromJsonElement(AccessState.serializer(), result))
                }
            } catch (e: IOException) {
                CallResult.Error(ApiError.Network(e.toUserMessage()))
            }
        }

    /**
     * `GET /usage` — the cumulative counters behind the composer's توکن
     * popover (prompt/completion/cached/total tokens, request count and
     * the last request's prompt size).
     */
    suspend fun usage(): CallResult<UsageTotals> = withContext(Dispatchers.IO) {
        val request = authedRequest("/usage").get().build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) {
                    return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                }
                val result = root?.get("result")
                    ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                CallResult.Ok(json.decodeFromJsonElement(UsageTotals.serializer(), result))
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    // ------------------------------------------------------------------
    // store-woo tools (via /call; writes go through the approval gate)
    // ------------------------------------------------------------------

    suspend fun listProducts(
        page: Int = 1,
        perPage: Int = 20,
        search: String? = null,
        status: String? = null,
    ): CallResult<List<Product>> = call(
        tool = "store.products.list",
        input = buildJsonObject {
            put("page", page); put("per_page", perPage)
            if (!search.isNullOrBlank()) put("search", search)
            if (!status.isNullOrBlank()) put("status", status)
        },
        serializer = kotlinx.serialization.builtins.ListSerializer(Product.serializer()),
    )

    suspend fun getProduct(id: Long): CallResult<Product> = call(
        tool = "store.products.get",
        input = buildJsonObject { put("id", id) },
        serializer = Product.serializer(),
    )

    /** Write: first call returns ApprovalRequired; confirm with the token. */
    suspend fun createProduct(
        input: JsonElement,
        approvalToken: String? = null,
    ): CallResult<Product> = call("store.products.create", input, Product.serializer(), approvalToken)

    suspend fun updateProduct(
        input: JsonElement,
        approvalToken: String? = null,
    ): CallResult<Product> = call("store.products.update", input, Product.serializer(), approvalToken)

    suspend fun deleteProduct(
        id: Long,
        approvalToken: String? = null,
    ): CallResult<JsonElement> = call(
        tool = "store.products.delete",
        input = buildJsonObject { put("id", id) },
        serializer = JsonElement.serializer(),
        approvalToken = approvalToken,
    )

    suspend fun listOrders(
        page: Int = 1,
        perPage: Int = 20,
        status: String? = null,
    ): CallResult<List<Order>> = call(
        tool = "store.orders.list",
        input = buildJsonObject {
            put("per_page", perPage); put("page", page)
            if (!status.isNullOrBlank()) put("status", status)
        },
        serializer = kotlinx.serialization.builtins.ListSerializer(Order.serializer()),
    )

    suspend fun getOrder(id: Long): CallResult<Order> = call(
        tool = "store.orders.get",
        input = buildJsonObject { put("id", id) },
        serializer = Order.serializer(),
    )

    suspend fun updateOrder(
        input: JsonElement,
        approvalToken: String? = null,
    ): CallResult<Order> = call("store.orders.update", input, Order.serializer(), approvalToken)

    suspend fun inventoryUpdate(
        id: Long,
        quantity: Int? = null,
        stockStatus: String? = null,
        approvalToken: String? = null,
    ): CallResult<Product> = call(
        tool = "store.inventory.update",
        input = buildJsonObject {
            put("id", id)
            if (quantity != null) put("quantity", quantity)
            if (stockStatus != null) put("stock_status", stockStatus)
        },
        serializer = Product.serializer(),
        approvalToken = approvalToken,
    )

    suspend fun categories(): CallResult<List<Category>> = call(
        tool = "store.categories.list",
        input = buildJsonObject {},
        serializer = kotlinx.serialization.builtins.ListSerializer(Category.serializer()),
    )

    // ------------------------------------------------------------------
    // chat completions (JSON or SSE)
    // ------------------------------------------------------------------

    /** Non-streaming chat completion (`POST /v1/chat/completions`). */
    suspend fun chatCompletion(
        messages: List<ChatMessage>,
        model: String? = null,
        temperature: Double? = null,
        maxTokens: Int? = null,
    ): CallResult<ChatCompletionResult> = withContext(Dispatchers.IO) {
        val payload = buildJsonObject {
            if (model != null) put("model", model)
            put("stream", false)
            put("messages", buildJsonArray {
                messages.forEach { m ->
                    add(buildJsonObject {
                        put("role", m.role)
                        put("content", m.content)
                        m.toolCallId?.let { put("tool_call_id", it) }
                        if (m.toolCalls.isNotEmpty()) {
                            put("tool_calls", json.encodeToJsonElement(ListSerializer(ToolCall.serializer()), m.toolCalls))
                        }
                    })
                }
            })
            temperature?.let { put("temperature", it) }
            maxTokens?.let { put("max_tokens", it) }
        }
        val request = authedRequest("/v1/chat/completions")
            .post(payload.toString().toRequestBody(JSON_MEDIA)).build()
        try {
            client.newCall(request).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                val root = resp.parseJsonOrNull(text)
                if (resp.code !in 200..299) {
                    CallResult.Error(httpError(resp.code, root?.errorText()))
                } else if (root == null) {
                    CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                } else {
                    CallResult.Ok(parseChatCompletion(root))
                }
            }
        } catch (e: IOException) {
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    /**
     * Streaming chat completion.
     *
     * The bridge's `chat_route` currently answers with a single JSON
     * completion (no SSE), but the OpenAI contract allows `stream:true`
     * frames (`data: {...}` chunks + `[DONE]`). This emitter handles
     * BOTH: SSE frames token-by-token, and a plain JSON body as one
     * final message — so streaming UI works whichever the server does.
     */
    fun chatStream(
        messages: List<ChatMessageDto>,
        model: String?,
        onDelta: (String) -> Unit,
        onDone: (finalText: String, usage: Usage?) -> Unit,
        onError: (String) -> Unit,
    ): Call {
        val payload = buildJsonObject {
            put("model", model ?: "big-pickle")
            put("stream", true)
            put(
                "messages",
                buildJsonArray {
                    messages.forEach { m ->
                        add(buildJsonObject {
                            put("role", m.role)
                            put("content", m.content)
                        })
                    }
                },
            )
        }
        val request = authedRequest("/v1/chat/completions")
            .post(payload.toString().toRequestBody(JSON_MEDIA))
            .build()
        val call = client.newCall(request)
        // Run on IO so the UI thread is never blocked reading the socket.
        Thread {
            try {
                call.execute().use { resp ->
                    val body = resp.body ?: run { onError("پاسخ خالی از سرور رسید."); return@Thread }
                    val contentType = resp.header("Content-Type").orEmpty()
                    if (resp.code !in 200..299) {
                        val text = body.string()
                        val root = resp.parseJsonOrNull(text)
                        onError(httpError(resp.code, root?.errorText()).messageFa)
                        return@Thread
                    }
                    if (contentType.contains("text/event-stream")) {
                        streamSse(body, onDelta, onDone, onError)
                    } else {
                        val text = body.string()
                        val root = resp.parseJsonOrNull(text) ?: run { onError("پاسخ نامعتبر از سرور."); return@Thread }
                        val completion = parseChatCompletion(root)
                        if (completion.text.isBlank() && completion.toolCalls.isEmpty()) {
                            onError("پاسخ خالی از سرور رسید.")
                        } else {
                            onDone(completion.text, completion.usage)
                        }
                    }
                }
            } catch (e: IOException) {
                if (!call.isCanceled()) onError(e.toUserMessage())
            } catch (e: Exception) {
                if (!call.isCanceled()) onError("خطای غیرمنتظره: ${e.javaClass.simpleName}")
            }
        }.start()
        return call
    }

    /** Flow-style streaming entry point for coroutines callers. */
    suspend fun chatCompletionStream(
        messages: List<ChatMessage>,
        model: String? = null,
        onDelta: (String) -> Unit,
    ): CallResult<ChatCompletionResult> = withContext(Dispatchers.IO) {
        val payload = buildJsonObject {
            if (model != null) put("model", model)
            put("stream", true)
            put("messages", buildJsonArray {
                messages.forEach { m ->
                    add(buildJsonObject {
                        put("role", m.role)
                        put("content", m.content)
                    })
                }
            })
        }
        val request = authedRequest("/v1/chat/completions")
            .post(payload.toString().toRequestBody(JSON_MEDIA)).build()
        val call = client.newCall(request)
        try {
            call.execute().use { resp ->
                val body = resp.body ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ خالی از سرور رسید."))
                val contentType = resp.header("Content-Type").orEmpty()
                if (resp.code !in 200..299) {
                    val text = body.string()
                    val root = resp.parseJsonOrNull(text)
                    return@use CallResult.Error(httpError(resp.code, root?.errorText()))
                }
                if (contentType.contains("text/event-stream")) {
                    val sb = StringBuilder()
                    var usage: Usage? = null
                    var lastToolCalls: List<ToolCall> = emptyList()
                    try {
                        val reader = body.source()
                        while (!reader.exhausted()) {
                            currentCoroutineContext().ensureActive()
                            val line = reader.readUtf8Line() ?: break
                            val data = parseSseLine(line) ?: continue
                            if (data == "[DONE]") break
                            val root = runCatching { json.parseToJsonElement(data) }.getOrNull() ?: continue
                            val delta = extractDelta(root as? JsonObject)
                            if (delta.isNotEmpty()) {
                                sb.append(delta)
                                onDelta(delta)
                            }
                            (root as? JsonObject)?.getUsage()?.let { usage = it }
                            extractToolCalls(root as? JsonObject)?.let { lastToolCalls = it }
                        }
                    } catch (e: IOException) {
                        return@use CallResult.Error(ApiError.Network(e.toUserMessage()))
                    }
                    if (sb.isBlank() && lastToolCalls.isEmpty()) {
                        CallResult.Error(ApiError.InvalidResponse("پاسخ خالی از سرور رسید."))
                    } else {
                        CallResult.Ok(ChatCompletionResult(text = sb.toString(), toolCalls = lastToolCalls, usage = usage))
                    }
                } else {
                    val text = body.string()
                    val root = resp.parseJsonOrNull(text)
                        ?: return@use CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور."))
                    val completion = parseChatCompletion(root)
                    if (completion.text.isNotBlank()) onDelta(completion.text)
                    CallResult.Ok(completion)
                }
            }
        } catch (e: IOException) {
            if (call.isCanceled()) throw e
            CallResult.Error(ApiError.Network(e.toUserMessage()))
        }
    }

    private fun streamSse(
        body: ResponseBody,
        onDelta: (String) -> Unit,
        onDone: (String, Usage?) -> Unit,
        onError: (String) -> Unit,
    ) {
        val reader = body.source()
        val sb = StringBuilder()
        var usage: Usage? = null
        try {
            while (!reader.exhausted()) {
                val line = reader.readUtf8Line() ?: break
                val data = parseSseLine(line) ?: continue
                if (data == "[DONE]") break
                val root = runCatching { json.parseToJsonElement(data) }.getOrNull() ?: continue
                val delta = extractDelta(root as? JsonObject)
                if (delta.isNotEmpty()) {
                    sb.append(delta)
                    onDelta(delta)
                }
                (root as? JsonObject)?.getUsage()?.let { usage = it }
            }
        } catch (e: IOException) {
            onError(e.toUserMessage())
            return
        }
        if (sb.isBlank()) {
            onError("پاسخ خالی از سرور رسید.")
        } else {
            onDone(sb.toString(), usage)
        }
    }

    // ------------------------------------------------------------------
    // internals
    // ------------------------------------------------------------------

    private fun authedRequest(path: String): Request.Builder {
        val b = Request.Builder().url(baseUrl.trimEnd('/') + path)
        val token = tokenProvider()?.trim()
        if (!token.isNullOrEmpty()) b.header("Authorization", "Bearer $token")
        return b
    }

    private fun <T> decodeCallResponse(tool: String, resp: Response, serializer: KSerializer<T>): CallResult<T> {
        val text = resp.body?.string().orEmpty()
        val root = resp.parseJsonOrNull(text)
        if (root?.get("requires_approval")?.jsonPrimitive?.booleanOrNull == true) {
            val token = root["approval"]?.jsonPrimitive?.contentOrNull
            return if (token.isNullOrBlank()) {
                CallResult.Error(ApiError.MissingApprovalToken)
            } else {
                CallResult.ApprovalRequired(
                    ApprovalRequest(
                        requiresApproval = true,
                        approval = token,
                        tool = root["tool"]?.jsonPrimitive?.contentOrNull ?: tool,
                        input = root["input"] ?: JsonNull,
                        expiresIn = root["expires_in"]?.jsonPrimitive?.intOrNull?.toLong() ?: 600,
                    ),
                )
            }
        }
        if (resp.code !in 200..299) {
            return CallResult.Error(httpError(resp.code, root?.errorText()))
        }
        val result = root?.get("result") ?: return CallResult.Error(ApiError.InvalidResponse("پاسخ نامعتبر از سرور ($tool)."))
        return try {
            @Suppress("UNCHECKED_CAST")
            val ser = serializer as KSerializer<T>
            CallResult.Ok(json.decodeFromJsonElement(ser, result))
        } catch (e: Exception) {
            CallResult.Error(ApiError.InvalidResponse("خواندن پاسخ $tool ناموفق بود."))
        }
    }

    private fun Response.parseJsonOrNull(text: String): JsonObject? =
        runCatching { json.parseToJsonElement(text) as? JsonObject }.getOrNull()

    private fun JsonObject.errorText(): String? =
        (this["error"]?.jsonPrimitive?.contentOrNull)
            ?.takeIf { it.isNotBlank() }
            ?: (this["error"] as? JsonObject)?.get("message")?.jsonPrimitive?.contentOrNull

    private fun JsonObject.getUsage(): Usage? {
        val u = this["usage"] ?: return null
        return runCatching { json.decodeFromJsonElement(Usage.serializer(), u) }.getOrNull()
    }

    private fun parseChatCompletion(root: JsonObject): ChatCompletionResult {
        val choices = root["choices"] as? JsonArray
        val first = choices?.firstOrNull() as? JsonObject
        val msg = first?.get("message") as? JsonObject
        val text = when (val c = msg?.get("content")) {
            is JsonPrimitive -> c.contentOrNull.orEmpty()
            is JsonArray -> c.mapNotNull { (it as? JsonObject)?.get("text")?.jsonPrimitive?.contentOrNull }.joinToString("")
            else -> root["content"]?.jsonPrimitive?.contentOrNull.orEmpty()
        }
        return ChatCompletionResult(
            id = root["id"]?.jsonPrimitive?.contentOrNull,
            model = root["model"]?.jsonPrimitive?.contentOrNull,
            text = text,
            toolCalls = extractToolCalls(msg) ?: extractToolCalls(root).orEmpty(),
            usage = root.getUsage(),
            finishReason = first?.get("finish_reason")?.jsonPrimitive?.contentOrNull,
        )
    }

    private fun extractToolCalls(obj: JsonObject?): List<ToolCall>? {
        val arr = obj?.get("tool_calls") as? JsonArray ?: return null
        return runCatching {
            json.decodeFromJsonElement(
                kotlinx.serialization.builtins.ListSerializer(ToolCall.serializer()),
                arr,
            )
        }.getOrNull()
    }

    private fun extractDelta(obj: JsonObject?): String {
        if (obj == null) return ""
        val choices = obj["choices"] as? JsonArray ?: return ""
        val first = choices.firstOrNull() as? JsonObject ?: return ""
        val delta = first["delta"] as? JsonObject
        if (delta != null) {
            return delta["content"]?.jsonPrimitive?.contentOrNull
                ?: delta["reasoning_content"]?.jsonPrimitive?.contentOrNull.orEmpty()
        }
        val msg = first["message"] as? JsonObject
        return msg?.get("content")?.jsonPrimitive?.contentOrNull.orEmpty()
    }

    companion object {
        const val DEFAULT_BASE_URL = "http://127.0.0.1:8080"

        /**
         * Catalog of runtime-installable plugin bundles: `catalog.json` on
         * the rolling `plugins` GitHub release, rebuilt from main by CI. The
         * APK ships no plugin bundles; this list is where a fresh install
         * gets store-woo, zenproxy, agent and the tool plugins.
         */
        const val DEFAULT_PLUGIN_CATALOG_URL =
            "https://github.com/hossien91/rust-ai-shop/releases/download/plugins/catalog.json"

        private val JSON_MEDIA = "application/json; charset=utf-8".toMediaType()

        /**
         * Validate a user-entered base URL (Settings screen).
         *
         * Rules: must be a valid http/https URL with a host. Plain HTTP is
         * allowed only for loopback hosts (127.0.0.1, localhost, 10.0.2.2 —
         * emulator alias for the host machine). Any remote host must be
         * HTTPS; release builds additionally warn (the caller shows the
         * warning) because the bearer token would travel in cleartext.
         *
         * Returns null when valid, otherwise a Persian error for the UI.
         */
        fun validateBaseUrl(raw: String): String? {
            val value = raw.trim()
            if (value.isEmpty()) return "آدرس سرور را وارد کنید."
            val uri = runCatching { URI(value) }.getOrNull()
                ?: return "آدرس سرور معتبر نیست."
            val scheme = uri.scheme?.lowercase()
            if (scheme != "http" && scheme != "https") return "آدرس باید با http:// یا https:// شروع شود."
            val host = uri.host?.lowercase()
            if (host.isNullOrEmpty()) return "آدرس سرور معتبر نیست (میزبان ندارد)."
            val isLoopback = host == "127.0.0.1" || host == "localhost" || host == "10.0.2.2"
            if (scheme == "http" && !isLoopback) {
                return "برای سرور راه‌دور فقط HTTPS مجاز است؛ HTTP فقط برای لوکال (127.0.0.1) است."
            }
            return null
        }

        /** True when [url] is a local-dev address (loopback, any scheme). */
        fun isLoopbackUrl(url: String): Boolean {
            val host = runCatching { URI(url.trim()).host?.lowercase() }.getOrNull() ?: return false
            return host == "127.0.0.1" || host == "localhost" || host == "10.0.2.2"
        }
    }
}

/** Parsed chat completion (non-streaming or final streamed result). */
data class ChatCompletionResult(
    val id: String? = null,
    val model: String? = null,
    val text: String = "",
    val toolCalls: List<ToolCall> = emptyList(),
    val usage: Usage? = null,
    val finishReason: String? = null,
)

/**
 * `GET|PUT /access`: the composer's access mode as the host holds it —
 * `ask` (confirm every write), `full` (all tools) or `readonly`.
 *
 * Declared here rather than in `Models.kt` because only this file is
 * owned by the composer-wiring change; the shape mirrors the DTOs there.
 */
@Serializable
data class AccessState(val mode: String = "ask")

/**
 * `GET /usage`: cumulative token counters behind the composer's توکن
 * popover. The snake_case names match the JSON exactly, and every field
 * has a default so a partial body decodes instead of erroring.
 */
@Serializable
data class UsageTotals(
    val prompt_tokens: Long = 0,
    val completion_tokens: Long = 0,
    val cached_tokens: Long = 0,
    val total_tokens: Long = 0,
    val requests: Long = 0,
    val last_prompt_tokens: Long = 0,
)

/**
 * One SSE `data:` line payload, or null for non-data lines
 * (`event:`, `:comment`, blank). `[DONE]` is returned as-is.
 */
fun parseSseLine(line: String): String? {
    val trimmed = line.trimEnd('\r', '\n')
    if (!trimmed.startsWith("data:")) return null
    return trimmed.removePrefix("data:").trim()
}

// ----------------------------------------------------------------------
// Result / error types
// ----------------------------------------------------------------------

/** Result of one bridge call. [ApprovalRequired] carries the minted token. */
sealed interface CallResult<out T> {
    data class Ok<T>(val value: T) : CallResult<T>
    data class ApprovalRequired(val request: ApprovalRequest) : CallResult<Nothing> {
        // Back-compat accessors for existing UI code.
        val token: String get() = request.approval
        val tool: String get() = request.tool
        val input: JsonElement get() = request.input
    }
    data class Error(val error: ApiError) : CallResult<Nothing> {
        val messageFa: String get() = error.messageFa
    }
}

/**
 * Structured API errors. Every variant is safe to show/log: none of them
 * ever contains the bearer token, approval token, or secret values.
 */
sealed interface ApiError {
    val messageFa: String

    /** Authorization failed (401) — token missing/invalid. */
    data class Unauthorized(
        override val messageFa: String = "دسترسی تأیید نشده است (توکن نامعتبر یا نیست)؛ تنظیمات اتصال را بررسی کنید.",
    ) : ApiError

    /** Forbidden (403) — e.g. approval token unknown/expired/mismatched. */
    data class Forbidden(
        val serverMessage: String? = null,
        override val messageFa: String = if (
            serverMessage != null && serverMessage.contains("approval", ignoreCase = true)
        ) "تأیید نامعتبر یا منقضی شده است؛ عملیات را دوباره شروع کنید." else "دسترسی رد شد (۴۰۳).",
    ) : ApiError

    /** Route not found (404). */
    data class NotFound(
        override val messageFa: String = "مسیر درخواستی روی سرور یافت نشد (۴۰۴).",
    ) : ApiError

    /** Bad gateway (502) — tool/backend failure on the server. */
    data class BadGateway(
        override val messageFa: String = "سرور نتوانست عملیات را کامل کند (۵۰۲).",
    ) : ApiError

    /** Service unavailable (503) — e.g. unhealthy plugin upstream. */
    data class Unavailable(
        override val messageFa: String = "سرویس فعلاً در دسترس نیست (۵۰۳).",
    ) : ApiError

    /** Other HTTP error with a (sanitized) server message. */
    data class Server(
        val code: Int,
        override val messageFa: String,
    ) : ApiError

    /** Client-side request problem (missing tool, bad JSON, ...). */
    data class BadRequest(
        val serverMessage: String? = null,
        override val messageFa: String = serverMessage?.take(160)?.let { "درخواست نامعتبر است: $it" }
            ?: "درخواست نامعتبر است.",
    ) : ApiError

    /** Network failure (connect/timeout/...). Never carries secrets. */
    data class Network(
        override val messageFa: String,
    ) : ApiError

    /** Response body could not be understood (bad JSON / wrong shape). */
    data class InvalidResponse(
        override val messageFa: String,
    ) : ApiError

    /** Server minted no approval token for a write call. */
    data object MissingApprovalToken : ApiError {
        override val messageFa: String = "توکن تأیید از سرور نیامد؛ دوباره تلاش کنید."
    }
}

sealed interface HealthResult {
    data class Connected(val ok: Boolean = true, val detail: String? = null) : HealthResult
    data class Unreachable(val messageFa: String) : HealthResult
}

// Back-compat typealiases for older imports (UsageDto / ChatMessageDto).
typealias UsageDto = Usage
typealias ChatMessageDto = ChatMessage

/** Maps IO failures to user-facing Persian messages. Never leaks secrets. */
fun IOException.toUserMessage(): String = when (this) {
    is SocketTimeoutException -> "اتصال به سرور خیلی طول کشید؛ دوباره تلاش کنید."
    is ConnectException -> "اتصال به سرور برقرار نشد؛ مطمئن شوید سرویس اجرا است."
    else -> "مشکل شبکه: دوباره تلاش کنید."
}

/** Map an HTTP status (plus the server's `error` string) to [ApiError]. */
fun httpError(code: Int, serverError: String?): ApiError = when (code) {
    400 -> ApiError.BadRequest(serverError)
    401 -> ApiError.Unauthorized()
    403 -> ApiError.Forbidden(serverError)
    404 -> ApiError.NotFound()
    // 502 carries the tool's own message ("no loaded plugin provides the
    // tool `model.chat`", an upstream failure, ...). Dropping it left the UI
    // showing a bare (۵۰۲) for every distinct server-side cause.
    502 -> ApiError.BadGateway(
        serverError?.takeIf { it.isNotBlank() }?.let { detail ->
            "${ApiError.BadGateway().messageFa} ${detail.take(160)}"
        } ?: ApiError.BadGateway().messageFa,
    )
    503 -> ApiError.Unavailable()
    else -> ApiError.Server(
        code = code,
        messageFa = serverError?.takeIf { it.isNotBlank() }?.let { "خطای سرور ($code): ${it.take(160)}" } ?: "خطای سرور ($code).",
    )
}

/** Back-compat string helper (older call sites). */
fun httpErrorMessage(code: Int, serverError: String?, rawBody: String): String =
    httpError(code, serverError).messageFa

fun JsonElement?.errorTextSafe(): String? = this?.jsonPrimitive?.contentOrNull
