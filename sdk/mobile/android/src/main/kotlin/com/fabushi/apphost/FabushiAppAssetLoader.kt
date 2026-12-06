package com.fabushi.apphost

import android.net.Uri
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import androidx.webkit.WebViewAssetLoader
import java.io.ByteArrayInputStream
import java.security.SecureRandom

/**
 * Verified offline `fabushi-app://<app_id>/<rel_path>` asset loader for Android WebView.
 *
 * Implements both [WebViewAssetLoader.PathHandler] (for AndroidX domain-mapped asset serving)
 * and direct `shouldInterceptRequest` interception for custom `fabushi-app://` URIs.
 *
 * Security invariants:
 * - Pins host to [expectedAppId] (prevents cross-app asset exfiltration).
 * - Rejects path traversal (`..`, `\`, NUL, empty segments) prior to calling Rust Core.
 * - Serves SHA-256 verified bytes from Rust Core with strict `Content-Security-Policy`,
 *   `X-Content-Type-Options: nosniff`, `Cross-Origin-Resource-Policy: same-origin`,
 *   and `X-Fabushi-Asset-Sha256`.
 * - Injects the `fabushi.host.v1` receive bootstrap at document start (`<head>`) for main-frame
 *   HTML documents using a per-response cryptographic CSP nonce (zero race with inline scripts).
 */
class FabushiAppAssetLoader(
    expectedAppId: String,
    private val core: FabushiMobileAppCoreBridge,
) : WebViewAssetLoader.PathHandler {

    companion object {
        const val SCHEME = "fabushi-app"
        const val DEFAULT_ENTRY = "ui/web/index.html"
        const val DEFAULT_OFFLINE_CSP =
            "default-src 'self' fabushi-app:; script-src 'self' fabushi-app: 'wasm-unsafe-eval'; " +
                "style-src 'self' fabushi-app: 'unsafe-inline'; img-src 'self' fabushi-app: data: blob:; " +
                "connect-src 'none'; object-src 'none'; frame-ancestors 'none'; base-uri 'none';"

        internal const val BRIDGE_BOOTSTRAP_JS =
            "(function(){if(window.__fabushiBridgeBootstrapped)return;" +
                "window.__fabushiBridgeBootstrapped=true;" +
                "window.__fabushiHostReceive=function(msg){try{" +
                "var parsed=typeof msg==='string'?JSON.parse(msg):msg;" +
                "window.dispatchEvent(new CustomEvent('fabushi:hostMessage',{detail:parsed}));" +
                "}catch(_){}};})();"

        private val HEAD_OPEN_REGEX = Regex("<head\\b[^>]*>", RegexOption.IGNORE_CASE)
        private val SCRIPT_SRC_REGEX = Regex("(^|;\\s*)(script-src\\b[^;]*)", RegexOption.IGNORE_CASE)
        private val secureRandom = SecureRandom()

        /**
         * Validates `fabushi-app://<app_id>/<rel_path>` against host pinning and traversal rules.
         * Returns `(appId, relPath)` or `null` when unsafe.
         */
        fun validateUri(uri: Uri, expectedAppId: String): Pair<String, String>? {
            val scheme = uri.scheme?.lowercase() ?: return null
            if (scheme != SCHEME) return null
            val host = uri.host?.lowercase() ?: return null
            if (host != expectedAppId.lowercase()) return null

            val rawPath = uri.path ?: ""
            if (rawPath.contains('\\') || rawPath.contains('\u0000')) {
                return null
            }
            val normalized = rawPath.removePrefix("/").ifEmpty { DEFAULT_ENTRY }
            val segments = normalized.split('/')
            for (seg in segments) {
                if (seg.isEmpty() || seg == "." || seg == "..") {
                    return null
                }
            }
            return host to normalized
        }

        fun extractMimeAndCharset(contentType: String): Pair<String, String> {
            val parts = contentType.split(';')
            val mime = parts.firstOrNull()?.trim()?.ifEmpty { "application/octet-stream" }
                ?: "application/octet-stream"
            val charset = parts.drop(1)
                .map { it.trim() }
                .firstOrNull { it.startsWith("charset=", ignoreCase = true) }
                ?.substringAfter('=')
                ?.trim()
                ?: "utf-8"
            return mime to charset
        }

        /**
         * Injects the minimal `window.__fabushiHostReceive` bootstrap into `<head>` with a fresh
         * per-response cryptographic nonce so it executes before any bundled `<script>` while
         * preserving strict CSP without `'unsafe-inline'`.
         */
        internal fun injectDocumentStartBootstrap(
            htmlBytes: ByteArray,
            baseCsp: String,
        ): Pair<ByteArray, String> {
            val nonceBytes = ByteArray(16)
            secureRandom.nextBytes(nonceBytes)
            val nonce = nonceBytes.joinToString("") { "%02x".format(it) }
            val scriptTag = "<script nonce=\"$nonce\">$BRIDGE_BOOTSTRAP_JS</script>"

            val html = htmlBytes.toString(Charsets.UTF_8)
            val match = HEAD_OPEN_REGEX.find(html)
            val injectedHtml = if (match != null) {
                html.substring(0, match.range.last + 1) + scriptTag + html.substring(match.range.last + 1)
            } else {
                scriptTag + html
            }

            val updatedCsp = if (SCRIPT_SRC_REGEX.containsMatchIn(baseCsp)) {
                SCRIPT_SRC_REGEX.replaceFirst(baseCsp) { m ->
                    "${m.groupValues[1]}${m.groupValues[2]} 'nonce-$nonce'"
                }
            } else {
                "$baseCsp; script-src 'self' fabushi-app: 'nonce-$nonce' 'wasm-unsafe-eval';"
            }
            return injectedHtml.toByteArray(Charsets.UTF_8) to updatedCsp
        }
    }

    private val pinnedAppId: String = expectedAppId.lowercase()

    /**
     * AndroidX [WebViewAssetLoader.PathHandler] entrypoint for HTTPS-mapped virtual origins
     * (e.g., `https://appassets.androidplatform.net/fabushi-app/<rel_path>`).
     */
    override fun handle(path: String): WebResourceResponse {
        val clean = path.removePrefix("/").ifEmpty { DEFAULT_ENTRY }
        if (clean.contains('\\') || clean.contains('\u0000') || clean.split('/').any { it.isEmpty() || it == "." || it == ".." }) {
            return errorResponse(403, "Forbidden", "Unsafe asset path")
        }
        return resolveAndBuildResponse(pinnedAppId, clean, injectBootstrap = clean.endsWith(".html", ignoreCase = true))
    }

    /**
     * Direct `WebViewClient.shouldInterceptRequest` handler for `fabushi-app://<app_id>/<rel_path>`.
     * Fails closed with HTTP 403 for any cross-origin or untrusted scheme request inside the Mini-App WebView.
     */
    fun interceptRequest(request: WebResourceRequest): WebResourceResponse {
        val uri = request.url
        val validated = validateUri(uri, pinnedAppId)
            ?: return errorResponse(403, "Forbidden", "Blocked untrusted URI in sandboxed Mini-App WebView")
        return resolveAndBuildResponse(validated.first, validated.second, injectBootstrap = request.isForMainFrame)
    }

    fun isAllowedNavigation(uri: Uri): Boolean = validateUri(uri, pinnedAppId) != null

    /**
     * Builds an AndroidX [WebViewAssetLoader] wired to this verified offline handler.
     */
    fun asAndroidXAssetLoader(): WebViewAssetLoader =
        WebViewAssetLoader.Builder()
            .addPathHandler("/fabushi-app/$pinnedAppId/", this)
            .build()

    private fun resolveAndBuildResponse(
        appId: String,
        relPath: String,
        injectBootstrap: Boolean,
    ): WebResourceResponse {
        return try {
            val payload = core.resolveAsset(appId, relPath)
            val (mime, charset) = extractMimeAndCharset(payload.mimeType)
            val baseCsp = payload.cspHeader.trim().ifEmpty { DEFAULT_OFFLINE_CSP }
            val (responseBytes, effectiveCsp) = if (injectBootstrap && mime.equals("text/html", ignoreCase = true)) {
                injectDocumentStartBootstrap(payload.bytes, baseCsp)
            } else {
                payload.bytes to baseCsp
            }
            val headers = mapOf(
                "Content-Security-Policy" to effectiveCsp,
                "X-Content-Type-Options" to "nosniff",
                "Cross-Origin-Resource-Policy" to "same-origin",
                "Cache-Control" to "no-store",
                "X-Fabushi-Asset-Sha256" to payload.sha256,
            )
            WebResourceResponse(
                mime,
                charset,
                200,
                "OK",
                headers,
                ByteArrayInputStream(responseBytes),
            )
        } catch (e: FabushiAppCoreException.AppNotFound) {
            errorResponse(404, "Not Found", e.message ?: "Asset not found")
        } catch (e: FabushiAppCoreException.AppQuarantined) {
            errorResponse(423, "Locked", e.message ?: "App quarantined")
        } catch (e: Throwable) {
            errorResponse(403, "Forbidden", "Asset verification failed: ${e.message}")
        }
    }

    private fun errorResponse(statusCode: Int, reason: String, body: String): WebResourceResponse {
        val bytes = body.toByteArray(Charsets.UTF_8)
        return WebResourceResponse(
            "text/plain",
            "utf-8",
            statusCode,
            reason,
            mapOf(
                "Content-Security-Policy" to "default-src 'none';",
                "X-Content-Type-Options" to "nosniff",
                "Cache-Control" to "no-store",
            ),
            ByteArrayInputStream(bytes),
        )
    }
}
