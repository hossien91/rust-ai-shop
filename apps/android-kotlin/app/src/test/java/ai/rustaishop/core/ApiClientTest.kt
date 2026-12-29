package ai.rustaishop.core

import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * ApiClient against a fake bridge ([MockWebServer]) that mirrors the
 * `serve.rs` contract byte-for-byte:
 * - mint: `{"requires_approval":true,"approval":"tok","tool":...,"expires_in":600}`
 * - confirm ok: `{"result": {...}}`
 * - bad approval: 403 `{"error":"approval token is unknown; ..."}`
 * - auth: 401 `{"error":"unauthorized"}`
 */
class ApiClientTest {

    private lateinit var server: MockWebServer
    private lateinit var client: ApiClient

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        client = ApiClient(
            baseUrl = server.url("/").toString().trimEnd('/'),
            tokenProvider = { "test-token" },
            okHttp = OkHttpClient(),
        )
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun jsonResponse(code: Int, body: String) = MockResponse()
        .setResponseCode(code)
        .setHeader("Content-Type", "application/json")
        .setBody(body)

    @Test
    fun `approval flow mint then confirm runs exactly once`() = runTest {
        val input = buildJsonObject { put("name", "Hat") }
        server.enqueue(jsonResponse(200, """{"requires_approval":true,"approval":"tok-abc","tool":"store.products.create","input":{"name":"Hat"},"expires_in":600}"""))
        server.enqueue(jsonResponse(200, """{"result":{"id":99,"created":true}}"""))

        val minted = client.mintApproval("store.products.create", input)
        assertTrue(minted is CallResult.ApprovalRequired)
        val req = (minted as CallResult.ApprovalRequired).request
        assertEquals("tok-abc", req.approval)
        assertEquals(600L, req.expiresIn)
        // nothing ran yet: only the mint request hit the server, no approval field
        val mintBody = server.takeRequest().body.readUtf8()
        assertFalse(mintBody.contains("tok-abc"))
        assertTrue(mintBody.contains("store.products.create"))

        val confirmed = client.confirmApproved(req, kotlinx.serialization.json.JsonElement.serializer())
        assertTrue(confirmed is CallResult.Ok)
        val confirmBody = server.takeRequest().body.readUtf8()
        assertTrue(confirmBody.contains("tok-abc"))
        assertTrue(confirmBody.contains("store.products.create"))
    }

    @Test
    fun `bad approval token maps to Forbidden 403`() = runTest {
        val input = buildJsonObject { put("name", "Scarf") }
        server.enqueue(jsonResponse(403, """{"error":"approval token does not match this call"}"""))
        val confirmed = client.confirmApproved(
            "store.products.create", input, "wrong-token",
            kotlinx.serialization.json.JsonElement.serializer(),
        )
        assertTrue(confirmed is CallResult.Error)
        val err = (confirmed as CallResult.Error).error
        assertTrue(err is ApiError.Forbidden)
        assertTrue(err.messageFa.contains("تأیید نامعتبر"))
    }

    @Test
    fun `unauthorized 401 is distinct`() = runTest {
        server.enqueue(jsonResponse(401, """{"error":"unauthorized"}"""))
        val result = client.tools()
        assertTrue(result is CallResult.Error)
        assertTrue((result as CallResult.Error).error is ApiError.Unauthorized)
    }

    @Test
    fun `not found 404 and bad gateway 502 are distinct`() = runTest {
        server.enqueue(jsonResponse(404, """{"error":"no route for GET /nope"}"""))
        val r404 = client.call("store.nope", buildJsonObject {}, kotlinx.serialization.json.JsonElement.serializer())
        assertTrue((r404 as? CallResult.Error)?.error is ApiError.NotFound)

        server.enqueue(jsonResponse(502, """{"error":"unknown tool store.nope"}"""))
        val r502 = client.call("store.nope", buildJsonObject {}, kotlinx.serialization.json.JsonElement.serializer())
        assertTrue((r502 as? CallResult.Error)?.error is ApiError.BadGateway)
    }

    @Test
    fun `bearer token is sent on authed routes`() = runTest {
        server.enqueue(jsonResponse(200, """{"tools":[{"name":"store.products.list"}]}"""))
        client.tools()
        assertEquals("Bearer test-token", server.takeRequest().getHeader("Authorization"))
    }

    @Test
    fun `chat completion parses plain json`() = runTest {
        server.enqueue(
            jsonResponse(
                200,
                """{"id":"chatcmpl-1","object":"chat.completion","model":"big-pickle","choices":[{"index":0,"message":{"role":"assistant","content":"Hello!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}""",
            ),
        )
        val result = client.chatCompletion(listOf(ChatMessage.user("hi")), model = "big-pickle")
        assertTrue(result is CallResult.Ok)
        val ok = (result as CallResult.Ok).value
        assertEquals("Hello!", ok.text)
        assertEquals(8, ok.usage?.totalTokens)
        assertEquals("stop", ok.finishReason)
    }

    @Test
    fun `chat stream parses SSE frames`() = runTest {
        val sse = """
            data: {"choices":[{"delta":{"content":"Hel"}}]}

            data: {"choices":[{"delta":{"content":"lo!"}}]}

            data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}

            data: [DONE]

        """.trimIndent()
        server.enqueue(
            MockResponse()
                .setResponseCode(200)
                .setHeader("Content-Type", "text/event-stream")
                .setBody(sse),
        )
        val deltas = mutableListOf<String>()
        val result = client.chatCompletionStream(
            messages = listOf(ChatMessage.user("hi")),
            model = "big-pickle",
            onDelta = { deltas.add(it) },
        )
        assertTrue(result is CallResult.Ok)
        val ok = (result as CallResult.Ok).value
        assertEquals("Hello!", ok.text)
        assertEquals(listOf("Hel", "lo!"), deltas)
        assertEquals(8, ok.usage?.totalTokens)
        // stream flag was sent
        assertTrue(server.takeRequest().body.readUtf8().contains("\"stream\":true"))
    }

    @Test
    fun `health liveness fallback parses`() = runTest {
        server.enqueue(jsonResponse(200, """{"status":"ok"}"""))
        val r = client.health()
        assertTrue(r is CallResult.Ok)
        assertTrue((r as CallResult.Ok).value.isHealthy)
    }

    @Test
    fun `models parses openai list`() = runTest {
        server.enqueue(jsonResponse(200, """{"object":"list","data":[{"id":"big-pickle","object":"model","created":0,"owned_by":"opencode"}]}"""))
        val r = client.models()
        assertTrue(r is CallResult.Ok)
        assertEquals("big-pickle", (r as CallResult.Ok).value.single().id)
    }

    @Test
    fun `product create write is gated then confirmed`() = runTest {
        val input = buildJsonObject { put("name", "Hat"); put("regular_price", "1000") }
        server.enqueue(jsonResponse(200, """{"requires_approval":true,"approval":"tok-2","tool":"store.products.create","input":{"name":"Hat"},"expires_in":600}"""))
        val minted = client.createProduct(input)
        assertTrue(minted is CallResult.ApprovalRequired)
        server.enqueue(jsonResponse(200, """{"result":{"id":7,"name":"Hat","regular_price":"1000","stock_quantity":3}}"""))
        val confirmed = client.confirmApproved((minted as CallResult.ApprovalRequired).request, Product.serializer())
        assertTrue(confirmed is CallResult.Ok)
        assertEquals(7L, (confirmed as CallResult.Ok).value.id)
        assertEquals(3L, confirmed.value.stockQuantity)
    }

    @Test
    fun `error messages never contain token`() = runTest {
        server.enqueue(jsonResponse(401, """{"error":"unauthorized"}"""))
        val r = client.tools()
        val msg = (r as CallResult.Error).error.messageFa
        assertFalse(msg.contains("test-token"))
    }

    @Test
    fun `plugin catalog parses entries and install sends sha256 with auth`() = runTest {
        server.enqueue(
            jsonResponse(
                200,
                """{"schema":1,"plugins":[{"id":"store-woo","name":"WooCommerce store","version":"0.1.0","roles":["store"],"requires":["storage"],"size":318,"sha256":"abc123","url":"https://example.com/store-woo.zip"},{"id":"agent","name":"Agent loop","version":"0.2.0","roles":[],"requires":[],"size":276,"sha256":"def456","url":"https://example.com/agent.zip"}]}""",
            ),
        )
        val catalog = client.pluginCatalog(server.url("/catalog.json").toString())
        assertTrue(catalog is CallResult.Ok)
        val entries = (catalog as CallResult.Ok).value.plugins
        assertEquals(2, entries.size)
        assertEquals("store-woo", entries[0].id)
        assertEquals("abc123", entries[0].sha256)
        assertEquals(listOf("store"), entries[0].roles)

        server.enqueue(
            jsonResponse(
                200,
                """{"result":{"plugins":[{"id":"store-woo","version":"0.1.0","enabled":true,"loaded":true,"status":"loaded","roles":["store"],"tools":["store.products.list"]}]}}""",
            ),
        )
        val installed = client.installPluginFromUrl(
            entries[0].url,
            overwrite = true,
            sha256 = entries[0].sha256,
        )
        assertTrue(installed is CallResult.Ok)
        assertEquals("store-woo", (installed as CallResult.Ok).value.plugins.single().id)

        // The catalog fetch is unauthenticated; the install goes through the
        // bridge with the bearer token and the pinned digest.
        val catalogReq = server.takeRequest()
        assertEquals("GET", catalogReq.method)
        assertEquals("/catalog.json", catalogReq.path)
        assertEquals(null, catalogReq.getHeader("Authorization"))
        val installReq = server.takeRequest()
        assertEquals("POST", installReq.method)
        assertEquals("/plugins/install", installReq.path)
        assertEquals("Bearer test-token", installReq.getHeader("Authorization"))
        val body = installReq.body.readUtf8()
        assertTrue(body.contains("\"url\":\"https://example.com/store-woo.zip\""))
        assertTrue(body.contains("\"overwrite\":true"))
        assertTrue(body.contains("\"sha256\":\"abc123\""))
    }

    @Test
    fun `plugin catalog accepts a bare array`() = runTest {
        server.enqueue(
            jsonResponse(
                200,
                """[{"id":"agent","name":"Agent loop","version":"0.2.0","url":"https://example.com/agent.zip","sha256":"def456"}]""",
            ),
        )
        val catalog = client.pluginCatalog(server.url("/catalog.json").toString())
        assertTrue(catalog is CallResult.Ok)
        assertEquals("agent", (catalog as CallResult.Ok).value.plugins.single().id)
    }

    @Test
    fun `plugin catalog rejects remote plain http without a request`() = runTest {
        val result = client.pluginCatalog("http://example.com/catalog.json")
        assertTrue(result is CallResult.Error)
        assertTrue((result as CallResult.Error).error is ApiError.Network)
        assertEquals(0, server.requestCount)
    }
}
