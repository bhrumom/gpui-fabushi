package com.fabushi.apphost

import android.annotation.SuppressLint
import android.graphics.Bitmap
import android.net.Uri
import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.ViewGroup
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

private const val FABUSHI_BRIDGE_JS_NAME = "FabushiNativeBridge"

/**
 * `@JavascriptInterface` bound at `window.FabushiNativeBridge` implementing the
 * `fabushi.host.v1` JSON-RPC bridge over Android WebView into Rust Core (`FabushiMobileAppCore`).
 */
internal class FabushiAndroidJsBridge(
    private val appId: String,
    private val stateHolder: FabushiAppHostStateHolder,
    private val scope: CoroutineScope,
    private val webViewProvider: () -> WebView?,
    private val onClose: (() -> Unit)?,
) {
    private val json = Json { ignoreUnknownKeys = true }

    @JavascriptInterface
    fun postMessage(requestJson: String) {
        if (requestJson.isBlank()) return

        val parsedReq = runCatching { json.parseToJsonElement(requestJson).jsonObject }.getOrNull()
        val requestMethod = parsedReq?.get("method")?.jsonPrimitive?.content.orEmpty()
        val requestParams = parsedReq?.get("params")?.jsonObject

        scope.launch(Dispatchers.IO) {
            // Strict origin verification: only execute RPCs while the main frame is on fabushi-app://<appId>/
            val originTrusted = withContext(Dispatchers.Main) {
                val currentUrl = webViewProvider()?.url ?: return@withContext false
                FabushiAppAssetLoader.validateUri(Uri.parse(currentUrl), appId) != null
            }
            if (!originTrusted) return@launch

            val responseJson = try {
                stateHolder.core.dispatchBridgeRpc(appId, requestJson)
            } catch (err: Throwable) {
                buildInternalErrorJson(err.message ?: "Rust Core dispatch failed")
            }

            // Only trigger native UI side effects AFTER Rust Core authorizes the RPC (`ok == true`).
            val authorizedOk = runCatching {
                json.parseToJsonElement(responseJson).jsonObject["ok"]?.jsonPrimitive?.booleanOrNull == true
            }.getOrDefault(false)

            withContext(Dispatchers.Main) {
                if (authorizedOk && requestMethod.isNotEmpty()) {
                    handleNativeSideEffect(requestMethod, requestParams)
                }
                val wv = webViewProvider() ?: return@withContext
                val escaped = jsonQuote(responseJson)
                wv.evaluateJavascript("window.__fabushiHostReceive && window.__fabushiHostReceive($escaped);", null)
            }
        }
    }

    private fun handleNativeSideEffect(method: String, params: JsonObject?) {
        when (method) {
            "ui.toast" -> {
                val msg = params?.get("message")?.jsonPrimitive?.content ?: return
                stateHolder.showToast(msg)
            }
            "ui.close" -> {
                onClose?.invoke()
            }
            "ui.haptics" -> {
                val wv = webViewProvider() ?: return
                val feedback = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    HapticFeedbackConstants.CONFIRM
                } else {
                    HapticFeedbackConstants.VIRTUAL_KEY
                }
                wv.performHapticFeedback(feedback)
            }
        }
    }

    private fun buildInternalErrorJson(message: String): String {
        val safeMsg = jsonQuote(message)
        return """{"protocol":"fabushi.host.v1","id":"","ok":false,"error":{"code":-32603,"kind":"INTERNAL_ERROR","message":$safeMsg}}"""
    }
}

/**
 * Escapes an arbitrary string into a JS-safe JSON string literal suitable for `evaluateJavascript`,
 * neutralizing quotes, backslashes, `<`, line/paragraph separators (`\u2028`, `\u2029`),
 * and all ASCII control characters (`< 0x20`).
 */
internal fun jsonQuote(raw: String): String {
    val sb = StringBuilder(raw.length + 2)
    sb.append('"')
    for (ch in raw) {
        when (ch) {
            '"' -> sb.append("\\\"")
            '\\' -> sb.append("\\\\")
            '\n' -> sb.append("\\n")
            '\r' -> sb.append("\\r")
            '\t' -> sb.append("\\t")
            '<' -> sb.append("\\u003c")
            '\u2028' -> sb.append("\\u2028")
            '\u2029' -> sb.append("\\u2029")
            else -> {
                if (ch.code < 0x20) {
                    sb.append("\\u%04x".format(ch.code))
                } else {
                    sb.append(ch)
                }
            }
        }
    }
    sb.append('"')
    return sb.toString()
}

// ---------------------------------------------------------------------------
// Jetpack Compose WebView Host, Takeover Bar & Permission Diff Gate Dialog
// ---------------------------------------------------------------------------

@SuppressLint("SetJavaScriptEnabled")
@Composable
fun FabushiWebViewHost(
    appId: String,
    stateHolder: FabushiAppHostStateHolder,
    modifier: Modifier = Modifier,
    entryPath: String = FabushiAppAssetLoader.DEFAULT_ENTRY,
    onClose: (() -> Unit)? = null,
) {
    val uiState by stateHolder.state.collectAsState()
    val scope = rememberCoroutineScope()
    var webViewRef by remember { mutableStateOf<WebView?>(null) }

    val assetLoader = remember(appId, stateHolder.core) {
        FabushiAppAssetLoader(expectedAppId = appId, core = stateHolder.core)
    }

    val jsBridge = remember(appId, stateHolder) {
        FabushiAndroidJsBridge(
            appId = appId,
            stateHolder = stateHolder,
            scope = scope,
            webViewProvider = { webViewRef },
            onClose = onClose,
        )
    }

    DisposableEffect(appId) {
        onDispose {
            webViewRef?.apply {
                removeJavascriptInterface(FABUSHI_BRIDGE_JS_NAME)
                stopLoading()
                destroy()
            }
            webViewRef = null
        }
    }

    Column(modifier = modifier.fillMaxSize()) {
        val agentName = uiState.activeTakeoverAgent
        if (agentName != null) {
            FabushiTakeoverBar(
                agentName = agentName,
                onTakeOver = {
                    stateHolder.releaseTakeoverToHuman()
                    val eventJson =
                        """{"protocol":"fabushi.host.v1","event":"host.takeoverChanged","payload":{"active":false,"owner":"human"}}"""
                    webViewRef?.evaluateJavascript(
                        "window.__fabushiHostReceive && window.__fabushiHostReceive(${jsonQuote(eventJson)});",
                        null,
                    )
                },
            )
        }

        if (uiState.quarantinedAppIds.contains(appId)) {
            FabushiQuarantineRecoveryView(
                appId = appId,
                onRollback = { stateHolder.rollback(appId) },
            )
        } else {
            Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                AndroidView(
                    modifier = Modifier.fillMaxSize(),
                    factory = { context ->
                        WebView(context).apply {
                            layoutParams = ViewGroup.LayoutParams(
                                ViewGroup.LayoutParams.MATCH_PARENT,
                                ViewGroup.LayoutParams.MATCH_PARENT,
                            )
                            settings.javaScriptEnabled = true
                            settings.allowFileAccess = false
                            settings.allowContentAccess = false
                            @Suppress("DEPRECATION")
                            settings.allowFileAccessFromFileURLs = false
                            @Suppress("DEPRECATION")
                            settings.allowUniversalAccessFromFileURLs = false
                            // Isolated storage is routed exclusively via fabushi.host.v1 -> Rust Core SQLite
                            settings.domStorageEnabled = false
                            settings.databaseEnabled = false
                            settings.setSupportMultipleWindows(false)

                            addJavascriptInterface(jsBridge, FABUSHI_BRIDGE_JS_NAME)

                            webViewClient = object : WebViewClient() {
                                override fun shouldInterceptRequest(
                                    view: WebView,
                                    request: WebResourceRequest,
                                ): WebResourceResponse = assetLoader.interceptRequest(request)

                                override fun shouldOverrideUrlLoading(
                                    view: WebView,
                                    request: WebResourceRequest,
                                ): Boolean = !assetLoader.isAllowedNavigation(request.url)

                                override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
                                    // Defense-in-depth fallback alongside FabushiAppAssetLoader's <head> nonce script
                                    view.evaluateJavascript(FabushiAppAssetLoader.BRIDGE_BOOTSTRAP_JS, null)
                                }

                                override fun onRenderProcessGone(
                                    view: WebView,
                                    detail: RenderProcessGoneDetail,
                                ): Boolean {
                                    val reason = if (detail.didCrash()) {
                                        "Android WebView render process crashed"
                                    } else {
                                        "Android WebView render process killed by system"
                                    }
                                    stateHolder.recordCrash(appId, reason)
                                    return true
                                }
                            }

                            val cleanEntry = entryPath.removePrefix("/")
                            loadUrl("${FabushiAppAssetLoader.SCHEME}://$appId/$cleanEntry")
                            webViewRef = this
                        }
                    },
                )

                val toast = uiState.lastToastMessage
                if (toast != null) {
                    Surface(
                        color = Color(0xD8111827),
                        shape = RoundedCornerShape(20.dp),
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .padding(bottom = 14.dp),
                    ) {
                        Text(
                            text = toast,
                            color = Color.White,
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                        )
                    }
                }
            }
        }
    }

    val pendingDiff = uiState.pendingPermissionDiff
    if (pendingDiff != null) {
        FabushiPermissionDiffDialog(
            report = pendingDiff,
            onApprove = { stateHolder.approvePendingUpgrade() },
            onDismiss = { stateHolder.cancelPendingUpgrade() },
        )
    }
}

@Composable
fun FabushiTakeoverBar(
    agentName: String,
    onTakeOver: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .background(Color(0xFF4338CA))
            .padding(horizontal = 14.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            text = "AI Agent ($agentName) is driving this Mini-App",
            color = Color.White,
            style = MaterialTheme.typography.labelLarge,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.weight(1f),
        )
        Button(
            onClick = onTakeOver,
            colors = ButtonDefaults.buttonColors(
                containerColor = Color.White,
                contentColor = Color(0xFF3730A3),
            ),
        ) {
            Text("Take Over", fontWeight = FontWeight.Bold)
        }
    }
}

@Composable
fun FabushiQuarantineRecoveryView(
    appId: String,
    onRollback: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .fillMaxSize()
            .padding(24.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            text = "Mini-App Quarantined (Circuit Breaker)",
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.Bold,
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = "$appId exceeded its crash budget and was safely isolated. You can atomically roll back to the previous verified slot.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(16.dp))
        Button(onClick = onRollback) {
            Text("Rollback to Previous Version")
        }
    }
}

@Composable
fun FabushiPermissionDiffDialog(
    report: FabushiPermissionDiffReport,
    onApprove: () -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Review Permission Changes") },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "${report.appId}: ${report.fromVersion} → ${report.toVersion}",
                    fontWeight = FontWeight.SemiBold,
                )
                report.trustTierChanged?.let { tier ->
                    Text(
                        text = "Trust Tier: ${tier.from} → ${tier.to}" +
                            if (tier.downgraded) " (DOWNGRADE WARNING)" else "",
                        color = if (tier.downgraded) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary,
                        fontWeight = FontWeight.Medium,
                    )
                }
                if (report.addedRequired.isNotEmpty()) {
                    Text("New Required Permissions:", fontWeight = FontWeight.SemiBold)
                    report.addedRequired.forEach { cap -> Text("  • $cap") }
                }
                if (report.addedOptional.isNotEmpty()) {
                    Text("New Optional Permissions:", fontWeight = FontWeight.SemiBold)
                    report.addedOptional.forEach { cap -> Text("  • $cap") }
                }
                if (report.addedHosts.isNotEmpty()) {
                    Text("New Network Hosts:", fontWeight = FontWeight.SemiBold)
                    report.addedHosts.forEach { host -> Text("  • $host") }
                }
            }
        },
        confirmButton = {
            Button(onClick = onApprove) {
                Text("Approve & Upgrade")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        },
    )
}
