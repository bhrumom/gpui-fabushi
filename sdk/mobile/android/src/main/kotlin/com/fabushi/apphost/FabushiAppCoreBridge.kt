package com.fabushi.apphost

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

// ---------------------------------------------------------------------------
// Canonical Wire DTOs (aligned 1:1 with `fabushi_harness::apps::{mobile_ffi, installer}`)
// ---------------------------------------------------------------------------

data class FabushiMobileAssetPayload(
    val bytes: ByteArray,
    val mimeType: String,
    val cspHeader: String,
    val sha256: String,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is FabushiMobileAssetPayload) return false
        return bytes.contentEquals(other.bytes) &&
            mimeType == other.mimeType &&
            cspHeader == other.cspHeader &&
            sha256 == other.sha256
    }

    override fun hashCode(): Int {
        var result = bytes.contentHashCode()
        result = 31 * result + mimeType.hashCode()
        result = 31 * result + cspHeader.hashCode()
        result = 31 * result + sha256.hashCode()
        return result
    }
}

@Serializable
data class FabushiTrustTierChange(
    val from: String,
    val to: String,
    val downgraded: Boolean,
)

@Serializable
data class FabushiPermissionDiffReport(
    val appId: String,
    val fromVersion: String,
    val toVersion: String,
    val addedRequired: List<String> = emptyList(),
    val addedOptional: List<String> = emptyList(),
    val removedCapabilities: List<String> = emptyList(),
    val addedHosts: List<String> = emptyList(),
    val removedHosts: List<String> = emptyList(),
    val trustTierChanged: FabushiTrustTierChange? = null,
    val requiresUserApproval: Boolean,
)

@Serializable
data class FabushiCrashDecision(
    val appId: String,
    val crashCountInWindow: Int,
    val threshold: Int,
    val quarantined: Boolean,
    val status: String,
    val canRollback: Boolean,
    val reason: String,
)

@Serializable
data class FabushiInstalledAppRecord(
    val appId: String,
    val slug: String = "",
    val name: String,
    val version: String,
    val previousVersion: String? = null,
    val activeSlot: String,
    val previousSlot: String? = null,
    val packageSha256: String = "",
    val trustTier: String,
    val status: String = "active",
    val quarantineReason: String? = null,
    val grantedCapabilities: List<String> = emptyList(),
) {
    val isQuarantined: Boolean
        get() = status == "quarantined" || status == "safeDisabled"
}

@Serializable
data class FabushiDeclarativeUiEnvelope(
    val appId: String,
    val version: String,
    val sha256: String,
    val schema: MiniAppUiSchema,
)

sealed class FabushiAppCoreException(message: String, cause: Throwable? = null) :
    Exception(message, cause) {
    class NativeBindingMissing(message: String = "UniFFI native library libfabushi_app_core.so is not loaded") :
        FabushiAppCoreException(message)

    class InvalidArgument(message: String) : FabushiAppCoreException(message)
    class PermissionDiffRequired(val diff: FabushiPermissionDiffReport) :
        FabushiAppCoreException(
            "Upgrade for ${diff.appId} (${diff.fromVersion} -> ${diff.toVersion}) requires user approval"
        )

    class AppNotFound(message: String) : FabushiAppCoreException(message)
    class AppQuarantined(message: String) : FabushiAppCoreException(message)
    class IntegrityFailed(message: String) : FabushiAppCoreException(message)
    class StorageError(message: String) : FabushiAppCoreException(message)
    class RuntimeError(message: String, cause: Throwable? = null) : FabushiAppCoreException(message, cause)
}

// ---------------------------------------------------------------------------
// UniFFI Core Interface (1:1 with `sdk/mobile/uniffi/fabushi_app_core.udl`)
// ---------------------------------------------------------------------------

/**
 * Thread-safe Kotlin boundary matching `fabushi_harness::apps::mobile_ffi::FabushiMobileAppCore`.
 */
interface FabushiMobileAppCoreBridge : AutoCloseable {
    @Throws(FabushiAppCoreException::class)
    fun addTrustedPublicKey(keyId: String, publicKeyHex: String)

    fun setAllowLocalDev(allow: Boolean)

    fun setOfflineMode(offline: Boolean)

    @Throws(FabushiAppCoreException::class)
    fun inspectPackage(fappBytes: ByteArray): String

    @Throws(FabushiAppCoreException::class)
    fun installPackage(fappBytes: ByteArray, approvedDiff: Boolean): String

    @Throws(FabushiAppCoreException::class)
    fun rollbackApp(appId: String): String

    @Throws(FabushiAppCoreException::class)
    fun uninstallApp(appId: String, purgeData: Boolean): Boolean

    @Throws(FabushiAppCoreException::class)
    fun listInstalledApps(): String

    @Throws(FabushiAppCoreException::class)
    fun resolveAsset(appId: String, relPath: String): FabushiMobileAssetPayload

    @Throws(FabushiAppCoreException::class)
    fun dispatchBridgeRpc(appId: String, requestJson: String): String

    @Throws(FabushiAppCoreException::class)
    fun getDeclarativeUi(appId: String): String

    @Throws(FabushiAppCoreException::class)
    fun exportSyncDeltas(appId: String, sinceRev: Long): String

    @Throws(FabushiAppCoreException::class)
    fun mergeSyncDeltas(appId: String, batchJson: String): String

    @Throws(FabushiAppCoreException::class)
    fun recordAppCrash(appId: String, reason: String): String

    @Throws(FabushiAppCoreException::class)
    fun installPreviewPackage(fappBytes: ByteArray): String

    @Throws(FabushiAppCoreException::class)
    fun buildAndSignFappFromTree(filesJson: String, signingKeyHex: String?, forStore: Boolean): ByteArray

    @Throws(FabushiAppCoreException::class)
    fun computeTreeDiffJson(oldFilesJson: String, newFilesJson: String): String

    @Throws(FabushiAppCoreException::class)
    fun bumpManifestVersionJson(manifestJson: String, bumpKind: String, releaseNotes: String?): String

    @Throws(FabushiAppCoreException::class)
    fun runPreflightFappJson(fappBytes: ByteArray): String

    @Throws(FabushiAppCoreException::class)
    fun generateDeveloperSigningKeyJson(): String

    @Throws(FabushiAppCoreException::class)
    fun deriveDeveloperPublicKeyJson(signingKeyHex: String): String
}

/**
 * Reflective fail-closed adapter binding to UniFFI-generated
 * `uniffi.fabushi_app_core.FabushiMobileAppCore` without requiring codegen at lint time.
 *
 * Fails closed with [FabushiAppCoreException.NativeBindingMissing] if the Rust Core
 * UniFFI artifact is not packaged into the host APK.
 */
class UniFFIFabushiAppCoreAdapter(
    val dataDir: String,
    val platform: String = "android",
) : FabushiMobileAppCoreBridge {

    private val json = Json { ignoreUnknownKeys = true }
    private val handleClass: Class<*>
    private val handleInstance: Any

    init {
        try {
            handleClass = Class.forName("uniffi.fabushi_app_core.FabushiMobileAppCore")
            val ctor = handleClass.getConstructor(String::class.java, String::class.java)
            handleInstance = ctor.newInstance(dataDir, platform)
        } catch (e: ClassNotFoundException) {
            throw FabushiAppCoreException.NativeBindingMissing()
        } catch (e: Throwable) {
            throw mapUniFFIThrowable(e)
        }
    }

    override fun addTrustedPublicKey(keyId: String, publicKeyHex: String) {
        invokeUniFFI("addTrustedPublicKey", arrayOf(String::class.java, String::class.java), keyId, publicKeyHex)
    }

    override fun setAllowLocalDev(allow: Boolean) {
        invokeUniFFI("setAllowLocalDev", arrayOf(Boolean::class.javaPrimitiveType!!), allow)
    }

    override fun setOfflineMode(offline: Boolean) {
        invokeUniFFI("setOfflineMode", arrayOf(Boolean::class.javaPrimitiveType!!), offline)
    }

    override fun inspectPackage(fappBytes: ByteArray): String =
        invokeUniFFI("inspectPackage", arrayOf(ByteArray::class.java), fappBytes) as String

    override fun installPackage(fappBytes: ByteArray, approvedDiff: Boolean): String =
        invokeUniFFI(
            "installPackage",
            arrayOf(ByteArray::class.java, Boolean::class.javaPrimitiveType!!),
            fappBytes,
            approvedDiff,
        ) as String

    override fun rollbackApp(appId: String): String =
        invokeUniFFI("rollbackApp", arrayOf(String::class.java), appId) as String

    override fun uninstallApp(appId: String, purgeData: Boolean): Boolean =
        invokeUniFFI(
            "uninstallApp",
            arrayOf(String::class.java, Boolean::class.javaPrimitiveType!!),
            appId,
            purgeData,
        ) as Boolean

    override fun listInstalledApps(): String =
        invokeUniFFI("listInstalledApps", emptyArray()) as String

    override fun resolveAsset(appId: String, relPath: String): FabushiMobileAssetPayload {
        val raw = invokeUniFFI("resolveAsset", arrayOf(String::class.java, String::class.java), appId, relPath)
            ?: throw FabushiAppCoreException.RuntimeError("resolveAsset returned null")
        val cls = raw.javaClass
        val bytes = cls.getMethod("getBytes").invoke(raw) as ByteArray
        val mimeType = cls.getMethod("getMimeType").invoke(raw) as String
        val cspHeader = cls.getMethod("getCspHeader").invoke(raw) as String
        val sha256 = cls.getMethod("getSha256").invoke(raw) as String
        return FabushiMobileAssetPayload(bytes = bytes, mimeType = mimeType, cspHeader = cspHeader, sha256 = sha256)
    }

    override fun dispatchBridgeRpc(appId: String, requestJson: String): String =
        invokeUniFFI("dispatchBridgeRpc", arrayOf(String::class.java, String::class.java), appId, requestJson) as String

    override fun getDeclarativeUi(appId: String): String =
        invokeUniFFI("getDeclarativeUi", arrayOf(String::class.java), appId) as String

    override fun exportSyncDeltas(appId: String, sinceRev: Long): String {
        val uLongClass = ULong::class.java
        val method = handleClass.methods.firstOrNull { it.name == "exportSyncDeltas" && it.parameterCount == 2 }
            ?: throw FabushiAppCoreException.RuntimeError("exportSyncDeltas method missing on UniFFI handle")
        return try {
            val arg: Any = if (method.parameterTypes[1] == uLongClass) sinceRev.toULong() else sinceRev
            method.invoke(handleInstance, appId, arg) as String
        } catch (t: Throwable) {
            throw mapUniFFIThrowable(t)
        }
    }

    override fun mergeSyncDeltas(appId: String, batchJson: String): String =
        invokeUniFFI("mergeSyncDeltas", arrayOf(String::class.java, String::class.java), appId, batchJson) as String

    override fun recordAppCrash(appId: String, reason: String): String =
        invokeUniFFI("recordAppCrash", arrayOf(String::class.java, String::class.java), appId, reason) as String

    override fun installPreviewPackage(fappBytes: ByteArray): String =
        invokeUniFFI("installPreviewPackage", arrayOf(ByteArray::class.java), fappBytes) as String

    override fun buildAndSignFappFromTree(
        filesJson: String,
        signingKeyHex: String?,
        forStore: Boolean,
    ): ByteArray = invokeUniFFI(
        "buildAndSignFappFromTree",
        arrayOf(String::class.java, String::class.java, Boolean::class.javaPrimitiveType!!),
        filesJson,
        signingKeyHex,
        forStore,
    ) as ByteArray

    override fun computeTreeDiffJson(oldFilesJson: String, newFilesJson: String): String =
        invokeUniFFI(
            "computeTreeDiffJson",
            arrayOf(String::class.java, String::class.java),
            oldFilesJson,
            newFilesJson,
        ) as String

    override fun bumpManifestVersionJson(
        manifestJson: String,
        bumpKind: String,
        releaseNotes: String?,
    ): String = invokeUniFFI(
        "bumpManifestVersionJson",
        arrayOf(String::class.java, String::class.java, String::class.java),
        manifestJson,
        bumpKind,
        releaseNotes,
    ) as String

    override fun runPreflightFappJson(fappBytes: ByteArray): String =
        invokeUniFFI("runPreflightFappJson", arrayOf(ByteArray::class.java), fappBytes) as String

    override fun generateDeveloperSigningKeyJson(): String =
        invokeUniFFI("generateDeveloperSigningKeyJson", emptyArray()) as String

    override fun deriveDeveloperPublicKeyJson(signingKeyHex: String): String =
        invokeUniFFI("deriveDeveloperPublicKeyJson", arrayOf(String::class.java), signingKeyHex) as String

    override fun close() {
        runCatching { handleClass.getMethod("close").invoke(handleInstance) }
    }

    private fun invokeUniFFI(name: String, paramTypes: Array<Class<*>>, vararg args: Any?): Any? {
        return try {
            val method = handleClass.getMethod(name, *paramTypes)
            method.invoke(handleInstance, *args)
        } catch (t: Throwable) {
            throw mapUniFFIThrowable(t)
        }
    }

    private fun mapUniFFIThrowable(raw: Throwable): FabushiAppCoreException {
        val cause = if (raw is java.lang.reflect.InvocationTargetException && raw.targetException != null) {
            raw.targetException
        } else {
            raw
        }
        if (cause is FabushiAppCoreException) return cause
        val simpleName = cause.javaClass.simpleName
        val message = cause.message ?: cause.toString()
        return when (simpleName) {
            "InvalidArgument" -> FabushiAppCoreException.InvalidArgument(message)
            "PermissionDiffRequired" -> {
                val diffJson = runCatching {
                    cause.javaClass.getMethod("getDiffJson").invoke(cause) as? String
                }.getOrNull() ?: message
                runCatching {
                    json.decodeFromString<FabushiPermissionDiffReport>(diffJson)
                }.fold(
                    onSuccess = { FabushiAppCoreException.PermissionDiffRequired(it) },
                    onFailure = { FabushiAppCoreException.RuntimeError("Permission diff required: $diffJson", cause) },
                )
            }
            "AppNotFound" -> FabushiAppCoreException.AppNotFound(message)
            "AppQuarantined" -> FabushiAppCoreException.AppQuarantined(message)
            "IntegrityFailed" -> FabushiAppCoreException.IntegrityFailed(message)
            "StorageError" -> FabushiAppCoreException.StorageError(message)
            else -> FabushiAppCoreException.RuntimeError(message, cause)
        }
    }
}

// ---------------------------------------------------------------------------
// StateFlow Host Coordinator for Jetpack Compose
// ---------------------------------------------------------------------------

data class FabushiHostUiState(
    val installedApps: List<FabushiInstalledAppRecord> = emptyList(),
    val pendingPermissionDiff: FabushiPermissionDiffReport? = null,
    val activePreview: FabushiPreviewInstallResult? = null,
    val activeTakeoverAgent: String? = null,
    val quarantinedAppIds: Set<String> = emptySet(),
    val lastToastMessage: String? = null,
    val lastErrorMessage: String? = null,
)

class FabushiAppHostStateHolder(
    val core: FabushiMobileAppCoreBridge,
) {
    val studio: FabushiMiniAppStudioClient = FabushiMiniAppStudioClient(core)
    private val json = Json { ignoreUnknownKeys = true }
    private val _state = MutableStateFlow(FabushiHostUiState())
    val state: StateFlow<FabushiHostUiState> = _state.asStateFlow()

    private var pendingPackageBytes: ByteArray? = null

    fun refreshInstalledApps() {
        runCatching {
            val raw = core.listInstalledApps()
            json.decodeFromString<List<FabushiInstalledAppRecord>>(raw)
        }.onSuccess { apps ->
            _state.value = _state.value.copy(
                installedApps = apps,
                quarantinedAppIds = apps.filter { it.isQuarantined }.map { it.appId }.toSet(),
                lastErrorMessage = null,
            )
        }.onFailure { err ->
            _state.value = _state.value.copy(lastErrorMessage = err.message ?: err.toString())
        }
    }

    fun loadDeclarativeUi(appId: String): MiniAppUiSchema {
        val raw = core.getDeclarativeUi(appId)
        val env = json.decodeFromString<FabushiDeclarativeUiEnvelope>(raw)
        return env.schema
    }

    fun beginInstall(fappBytes: ByteArray) {
        try {
            core.installPackage(fappBytes, approvedDiff = false)
            pendingPackageBytes = null
            _state.value = _state.value.copy(pendingPermissionDiff = null, lastErrorMessage = null)
            refreshInstalledApps()
        } catch (diffErr: FabushiAppCoreException.PermissionDiffRequired) {
            pendingPackageBytes = fappBytes
            _state.value = _state.value.copy(pendingPermissionDiff = diffErr.diff)
        } catch (err: Throwable) {
            _state.value = _state.value.copy(lastErrorMessage = err.message ?: err.toString())
        }
    }

    fun approvePendingUpgrade() {
        val bytes = pendingPackageBytes ?: return
        runCatching {
            core.installPackage(bytes, approvedDiff = true)
        }.onSuccess {
            pendingPackageBytes = null
            _state.value = _state.value.copy(pendingPermissionDiff = null, lastErrorMessage = null)
            refreshInstalledApps()
        }.onFailure { err ->
            _state.value = _state.value.copy(lastErrorMessage = err.message ?: err.toString())
        }
    }

    fun cancelPendingUpgrade() {
        pendingPackageBytes = null
        _state.value = _state.value.copy(pendingPermissionDiff = null)
    }

    fun installPreview(fappBytes: ByteArray): FabushiPreviewInstallResult? {
        return runCatching {
            studio.installPreview(fappBytes)
        }.onSuccess { preview ->
            _state.value = _state.value.copy(activePreview = preview, lastErrorMessage = null)
        }.onFailure { err ->
            _state.value = _state.value.copy(lastErrorMessage = err.message ?: err.toString())
        }.getOrNull()
    }

    fun clearActivePreview(purgeData: Boolean = true) {
        val current = _state.value.activePreview ?: return
        runCatching { core.uninstallApp(current.appId, purgeData) }
        _state.value = _state.value.copy(activePreview = null)
    }

    fun rollback(appId: String) {
        runCatching {
            core.rollbackApp(appId)
        }.onSuccess {
            _state.value = _state.value.copy(
                quarantinedAppIds = _state.value.quarantinedAppIds - appId,
                lastErrorMessage = null,
            )
            refreshInstalledApps()
        }.onFailure { err ->
            _state.value = _state.value.copy(lastErrorMessage = err.message ?: err.toString())
        }
    }

    fun recordCrash(appId: String, reason: String) {
        runCatching {
            val raw = core.recordAppCrash(appId, reason)
            json.decodeFromString<FabushiCrashDecision>(raw)
        }.onSuccess { decision ->
            if (decision.quarantined) {
                _state.value = _state.value.copy(
                    quarantinedAppIds = _state.value.quarantinedAppIds + appId,
                )
            }
        }.onFailure { err ->
            _state.value = _state.value.copy(lastErrorMessage = err.message ?: err.toString())
        }
    }

    fun setTakeover(agentName: String?) {
        _state.value = _state.value.copy(activeTakeoverAgent = agentName)
    }

    fun releaseTakeoverToHuman() {
        _state.value = _state.value.copy(activeTakeoverAgent = null)
    }

    fun showToast(message: String?) {
        _state.value = _state.value.copy(lastToastMessage = message)
    }
}
