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

    @Test
    fun exercisesStudioClientDtosAndRedactsSigningKeyInToString() {
        val studio = FabushiMiniAppStudioClient(FakeStudioCoreBridge())
        val files = mapOf(
            "manifest.json" to FabushiStudioFileInput.Text("{}"),
            "assets/icon.png" to FabushiStudioFileInput.Binary(byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47)),
        )
        val encoded = studio.encodeFilesMap(files)
        assertTrue(encoded.contains("\"text\":\"{}\""))
        assertTrue(encoded.contains("\"base64\":\"iVBORw==\""))

        val preview = studio.buildAndLaunchPreview(files)
        assertEquals("preview.com.fabushi.demo", preview.appId)
        assertEquals("ui/web/index.html", preview.entryPath)
        assertTrue(preview.hasWebUi)
        assertTrue(preview.hasDeclarativeUi)

        val diff = studio.computeTreeDiff(files, files)
        assertEquals(3, diff.totalLinesAdded)
        assertEquals(true, diff.permissionDiff?.requiresUserApproval)
        assertEquals(FabushiFileChangeKind.MODIFIED, diff.files.first().kind)

        val bump = studio.bumpManifestVersion("{}", FabushiSemVerBumpKind.MINOR, "Added timeline")
        assertEquals("1.0.0", bump.previousVersion)
        assertEquals("1.1.0", bump.newVersion)
        assertEquals("Added timeline", bump.releaseNotes)

        val preflight = studio.runPreflight(byteArrayOf(0x50, 0x4B))
        assertTrue(preflight.passed)
        assertTrue(preflight.blockers.isEmpty())

        val keyMaterial = studio.generateDeveloperSigningKey()
        assertEquals(1, keyMaterial.schemaVersion)
        assertTrue(keyMaterial.toString().contains("<redacted>"))
        assertTrue(!keyMaterial.toString().contains(keyMaterial.signingKeyHex))

        val derived = studio.deriveDeveloperPublicKey(keyMaterial.signingKeyHex)
        assertEquals(keyMaterial.keyId, derived.keyId)
        assertEquals(keyMaterial.publicKeyHex, derived.publicKeyHex)
    }
}

private class FakeStudioCoreBridge : FabushiMobileAppCoreBridge {
    override fun addTrustedPublicKey(keyId: String, publicKeyHex: String) = Unit
    override fun setAllowLocalDev(allow: Boolean) = Unit
    override fun setOfflineMode(offline: Boolean) = Unit
    override fun inspectPackage(fappBytes: ByteArray): String = "{}"
    override fun installPackage(fappBytes: ByteArray, approvedDiff: Boolean): String = "{}"
    override fun rollbackApp(appId: String): String = "{}"
    override fun uninstallApp(appId: String, purgeData: Boolean): Boolean = true
    override fun listInstalledApps(): String = "[]"
    override fun resolveAsset(appId: String, relPath: String): FabushiMobileAssetPayload =
        FabushiMobileAssetPayload(ByteArray(0), "text/html", "", "")
    override fun dispatchBridgeRpc(appId: String, requestJson: String): String = "{}"
    override fun getDeclarativeUi(appId: String): String = "{}"
    override fun exportSyncDeltas(appId: String, sinceRev: Long): String = "{}"
    override fun mergeSyncDeltas(appId: String, batchJson: String): String = "{}"
    override fun recordAppCrash(appId: String, reason: String): String = "{}"
    override fun close() = Unit

    override fun installPreviewPackage(fappBytes: ByteArray): String = """
        {
          "appId": "preview.com.fabushi.demo",
          "sourceAppId": "com.fabushi.demo",
          "slug": "demo",
          "version": "1.1.0",
          "previewLaunchUrl": "fabushi-app://preview.com.fabushi.demo/ui/web/index.html",
          "hasDeclarativeUi": true,
          "hasWebUi": true
        }
    """.trimIndent()

    override fun buildAndSignFappFromTree(
        filesJson: String,
        signingKeyHex: String?,
        forStore: Boolean,
    ): ByteArray = byteArrayOf(0x50, 0x4B, 0x03, 0x04)

    override fun computeTreeDiffJson(oldFilesJson: String, newFilesJson: String): String = """
        {
          "oldTreeSha256": "aaa",
          "newTreeSha256": "bbb",
          "files": [
            {
              "path": "ui/web/index.html",
              "kind": "modified",
              "oldSha256": "111",
              "newSha256": "222",
              "isBinary": false,
              "unifiedDiff": "--- a/ui/web/index.html\n+++ b/ui/web/index.html\n@@ -1,1 +1,4 @@\n+<h1>v2</h1>",
              "linesAdded": 3,
              "linesRemoved": 0
            }
          ],
          "addedFiles": [],
          "modifiedFiles": ["ui/web/index.html"],
          "removedFiles": [],
          "totalLinesAdded": 3,
          "totalLinesRemoved": 0,
          "permissionDiff": {
            "appId": "com.fabushi.demo",
            "fromVersion": "1.0.0",
            "toVersion": "1.1.0",
            "addedRequired": ["net.fetch"],
            "addedHosts": ["api.fabushi.app"],
            "requiresUserApproval": true
          },
          "suggestedReleaseNotes": "Updated 1 file(s): ui/web/index.html. Line delta: +3 / -0."
        }
    """.trimIndent()

    override fun bumpManifestVersionJson(
        manifestJson: String,
        bumpKind: String,
        releaseNotes: String?,
    ): String {
        val notes = releaseNotes ?: "Release v1.1.0"
        return """
            {
              "previousVersion": "1.0.0",
              "newVersion": "1.1.0",
              "releaseNotes": "$notes",
              "manifestJson": "{\"version\":\"1.1.0\"}"
            }
        """.trimIndent()
    }

    override fun runPreflightFappJson(fappBytes: ByteArray): String = """
        {
          "passed": true,
          "distributionKind": "fappBundle",
          "contentSha256": "abc123",
          "reportHash": "def456",
          "blockers": [],
          "warnings": [],
          "inspectedFiles": ["manifest.json", "ui/web/index.html"],
          "estimatedInputTokens": 1020,
          "estimatedOutputTokens": 650,
          "summary": "Stage-1 preflight passed."
        }
    """.trimIndent()

    override fun generateDeveloperSigningKeyJson(): String = """
        {
          "schemaVersion": 1,
          "keyId": "dev-ed25519-0123456789abcdef",
          "publicKeyHex": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
          "signingKeyHex": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
          "createdAt": "2026-12-08T00:00:00Z"
        }
    """.trimIndent()

    override fun deriveDeveloperPublicKeyJson(signingKeyHex: String): String = """
        {
          "keyId": "dev-ed25519-0123456789abcdef",
          "publicKeyHex": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        }
    """.trimIndent()
}
