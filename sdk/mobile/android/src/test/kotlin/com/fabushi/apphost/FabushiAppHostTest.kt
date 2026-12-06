package com.fabushi.apphost

import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class FabushiAppHostTest {
    private val json = Json { ignoreUnknownKeys = true }

    @Test
    fun parsesAllDeclarativeWidgetKindAliases() {
        assertEquals(MiniAppWidgetKind.HEADER, MiniAppWidgetKind.parse("header"))
        assertEquals(MiniAppWidgetKind.METRIC_CARD, MiniAppWidgetKind.parse("metric_card"))
        assertEquals(MiniAppWidgetKind.METRIC_CARD, MiniAppWidgetKind.parse("MetricCard"))
        assertEquals(MiniAppWidgetKind.TEXT_INPUT, MiniAppWidgetKind.parse("textInput"))
        assertEquals(MiniAppWidgetKind.LIST_ITEM, MiniAppWidgetKind.parse("list_item"))
    }

    @Test
    fun extractsMimeAndCharsetCleanly() {
        val (mime, charset) = FabushiAppAssetLoader.extractMimeAndCharset("text/html; charset=utf-8")
        assertEquals("text/html", mime)
        assertEquals("utf-8", charset)

        val (wasmMime, _) = FabushiAppAssetLoader.extractMimeAndCharset("application/wasm")
        assertEquals("application/wasm", wasmMime)
    }

    @Test
    fun decodesRustMobileCoreDtos() {
        val diffJson = """
            {
              "appId": "com.fabushi.global-dharma",
              "fromVersion": "1.4.0",
              "toVersion": "1.5.0",
              "addedRequired": ["net.fetch"],
              "addedHosts": ["api.fabushi.app"],
              "requiresUserApproval": true
            }
        """.trimIndent()
        val diff = json.decodeFromString<FabushiPermissionDiffReport>(diffJson)
        assertEquals("com.fabushi.global-dharma", diff.appId)
        assertTrue(diff.requiresUserApproval)
        assertEquals(listOf("net.fetch"), diff.addedRequired)
        assertEquals(listOf("api.fabushi.app"), diff.addedHosts)

        val crashJson = """
            {
              "appId": "com.fabushi.global-dharma",
              "crashCountInWindow": 3,
              "threshold": 3,
              "quarantined": true,
              "status": "quarantined",
              "canRollback": true,
              "reason": "WebView render process crashed"
            }
        """.trimIndent()
        val crash = json.decodeFromString<FabushiCrashDecision>(crashJson)
        assertTrue(crash.quarantined)
        assertTrue(crash.canRollback)
    }

    @Test
    fun quotesJsStringsSafelyAgainstControlAndLineSeparatorInjection() {
        val raw = "a\"b\\c<script>\u2028\u2029\u0007"
        val quoted = jsonQuote(raw)
        assertTrue(quoted.startsWith("\"") && quoted.endsWith("\""))
        assertTrue(quoted.contains("\\u003cscript>"))
        assertTrue(quoted.contains("\\u2028"))
        assertTrue(quoted.contains("\\u2029"))
        assertTrue(quoted.contains("\\u0007"))
    }

    @Test
    fun injectsDocumentStartNonceBootstrapIntoHtmlAndCsp() {
        val html = "<!doctype html><html><head><title>App</title></head><body>Hi</body></html>"
        val (bytes, csp) = FabushiAppAssetLoader.injectDocumentStartBootstrap(
            html.toByteArray(Charsets.UTF_8),
            FabushiAppAssetLoader.DEFAULT_OFFLINE_CSP,
        )
        val out = bytes.toString(Charsets.UTF_8)
        assertTrue(out.contains("<head><script nonce=\""))
        assertTrue(out.contains("__fabushiHostReceive"))
        assertTrue(csp.contains("'nonce-"))
    }
}
