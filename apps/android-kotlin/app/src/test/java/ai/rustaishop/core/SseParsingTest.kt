package ai.rustaishop.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * SSE `data:` line parsing (OpenAI `stream:true` frames).
 */
class SseParsingTest {

    @Test
    fun `parses data lines`() {
        assertEquals("""{"a":1}""", parseSseLine("""data: {"a":1}"""))
        assertEquals("hello", parseSseLine("data: hello"))
        assertEquals("[DONE]", parseSseLine("data: [DONE]"))
    }

    @Test
    fun `ignores non-data lines`() {
        assertNull(parseSseLine("event: message"))
        assertNull(parseSseLine(": keep-alive comment"))
        assertNull(parseSseLine(""))
        assertNull(parseSseLine("id: 42"))
    }

    @Test
    fun `strips CRLF and extra spaces`() {
        assertEquals("x", parseSseLine("data:  x\r"))
        assertEquals("x", parseSseLine("data:x\n"))
    }

    @Test
    fun `base url validation`() {
        assertNull(ApiClient.validateBaseUrl("http://127.0.0.1:8080"))
        assertNull(ApiClient.validateBaseUrl("http://localhost:8080"))
        assertNull(ApiClient.validateBaseUrl("http://10.0.2.2:8080"))
        assertNull(ApiClient.validateBaseUrl("https://shop.example.com"))
        assertTrue(ApiClient.validateBaseUrl("http://shop.example.com") != null)
        assertTrue(ApiClient.validateBaseUrl("ftp://127.0.0.1") != null)
        assertTrue(ApiClient.validateBaseUrl("") != null)
        assertTrue(ApiClient.isLoopbackUrl("http://127.0.0.1:8080"))
        assertTrue(!ApiClient.isLoopbackUrl("https://shop.example.com"))
    }
}
