package com.fabushi.apphost

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.net.URI
import java.util.Base64

// ---------------------------------------------------------------------------
// Canonical Mobile Studio Wire DTOs
// Aligned 1:1 with `fabushi_harness::apps::{mobile_ffi, repo, preflight, repo_vault}`
// ---------------------------------------------------------------------------

sealed class FabushiStudioFileInput {
    data class Text(val content: String) : FabushiStudioFileInput()
    data class Binary(val bytes: ByteArray) : FabushiStudioFileInput() {
        override fun equals(other: Any?): Boolean =
            this === other || (other is Binary && bytes.contentEquals(other.bytes))

        override fun hashCode(): Int = bytes.contentHashCode()
    }

    internal fun toWireEntry(): Map<String, String> = when (this) {
        is Text -> mapOf("text" to content)
        is Binary -> mapOf("base64" to Base64.getEncoder().encodeToString(bytes))
    }
}

enum class FabushiSemVerBumpKind(val wireValue: String, val displayTitle: String) {
    PATCH("patch", "Patch"),
    MINOR("minor", "Minor"),
    MAJOR("major", "Major"),
}

@Serializable
data class FabushiPreviewInstallResult(
    val appId: String,
    val sourceAppId: String? = null,
    val slug: String,
    val version: String,
    val previewLaunchUrl: String,
    val hasDeclarativeUi: Boolean,
    val hasWebUi: Boolean,
) {
    val entryPath: String
        get() = runCatching {
            URI(previewLaunchUrl).path.orEmpty().removePrefix("/").ifEmpty { FabushiAppAssetLoader.DEFAULT_ENTRY }
        }.getOrDefault(FabushiAppAssetLoader.DEFAULT_ENTRY)
}

@Serializable
enum class FabushiFileChangeKind {
    @SerialName("added")
    ADDED,

    @SerialName("modified")
    MODIFIED,

    @SerialName("removed")
    REMOVED,
}

@Serializable
data class FabushiTreeFileDiff(
    val path: String,
    val kind: FabushiFileChangeKind,
    val oldSha256: String? = null,
    val newSha256: String? = null,
    val isBinary: Boolean = false,
    val unifiedDiff: String? = null,
    val linesAdded: Int = 0,
    val linesRemoved: Int = 0,
)

@Serializable
data class FabushiUpgradeDiffReport(
    val oldTreeSha256: String,
    val newTreeSha256: String,
    val files: List<FabushiTreeFileDiff> = emptyList(),
    val addedFiles: List<String> = emptyList(),
    val modifiedFiles: List<String> = emptyList(),
    val removedFiles: List<String> = emptyList(),
    val totalLinesAdded: Int = 0,
    val totalLinesRemoved: Int = 0,
    val permissionDiff: FabushiPermissionDiffReport? = null,
    val suggestedReleaseNotes: String = "",
)

@Serializable
data class FabushiManifestBumpResult(
    val previousVersion: String,
    val newVersion: String,
    val releaseNotes: String,
    val manifestJson: String,
)

@Serializable
data class FabushiPreflightFinding(
    val code: String,
    val severity: String,
    val path: String? = null,
    val message: String,
    val fixHint: String? = null,
)

@Serializable
data class FabushiPreflightReport(
    val passed: Boolean,
    val distributionKind: String = "fappBundle",
    val contentSha256: String,
    val reportHash: String,
    val blockers: List<FabushiPreflightFinding> = emptyList(),
    val warnings: List<FabushiPreflightFinding> = emptyList(),
    val inspectedFiles: List<String> = emptyList(),
    val estimatedInputTokens: Int = 0,
    val estimatedOutputTokens: Int = 0,
    val summary: String = "",
)

/**
 * Developer Ed25519 signing key payload matching `DeveloperSigningKeyVaultRecord` for
 * Android Keystore persistence and client-side E2EE `UserVault` sync.
 */
@Serializable
data class FabushiDeveloperSigningKeyMaterial(
    val schemaVersion: Int = 1,
    val keyId: String,
    val publicKeyHex: String,
    val signingKeyHex: String,
    val createdAt: String,
) {
    companion object {
        const val USER_VAULT_CATEGORY = "developer_keys"
        const val USER_VAULT_ITEM_NAME = "fabushi_miniapp_ed25519_v1"
    }

    override fun toString(): String =
        "FabushiDeveloperSigningKeyMaterial(schemaVersion=$schemaVersion, keyId=$keyId, publicKeyHex=$publicKeyHex, signingKeyHex=<redacted>, createdAt=$createdAt)"
}

@Serializable
data class FabushiDeveloperPublicKeyInfo(
    val keyId: String,
    val publicKeyHex: String,
)

/**
 * Revision checkpoint summary aligned 1:1 with `MiniAppRevisionDto`
 * (`/api/v1/fabushi/apps/{id}/repo/revisions`).
 */
@Serializable
data class FabushiStudioRevisionSummary(
    val revId: String,
    val appId: String,
    val parentRevId: String? = null,
    val branch: String = "main",
    val message: String,
    val authorKind: String = "user",
    val treeSha256: String = "",
    val fileCount: Int = 0,
    val releaseVersion: String? = null,
    val releaseChannel: String? = null,
    val createdAt: String = "",
)

// ---------------------------------------------------------------------------
// High-Level Typed Mobile Studio Client
// ---------------------------------------------------------------------------

/**
 * Typed Kotlin client wrapping pure-Rust mobile authoring, isolated preview, offline tree diff,
 * SemVer auto-bump, on-device Stage-1 preflight, and Ed25519 developer key APIs on
 * [FabushiMobileAppCoreBridge]. Zero `git` binary dependency.
 */
class FabushiMiniAppStudioClient(
    val core: FabushiMobileAppCoreBridge,
) {
    private val json = Json { ignoreUnknownKeys = true }

    @Throws(FabushiAppCoreException::class)
    fun installPreview(fappBytes: ByteArray): FabushiPreviewInstallResult {
        val raw = core.installPreviewPackage(fappBytes)
        return json.decodeFromString(raw)
    }

    @Throws(FabushiAppCoreException::class)
    fun buildPreviewPackage(files: Map<String, FabushiStudioFileInput>): ByteArray {
        val filesJson = encodeFilesMap(files)
        return core.buildAndSignFappFromTree(filesJson, signingKeyHex = null, forStore = false)
    }

    @Throws(FabushiAppCoreException::class)
    fun buildAndSignPackage(
        files: Map<String, FabushiStudioFileInput>,
        signingKeyHex: String?,
        forStore: Boolean,
    ): ByteArray {
        val filesJson = encodeFilesMap(files)
        return core.buildAndSignFappFromTree(filesJson, signingKeyHex, forStore)
    }

    @Throws(FabushiAppCoreException::class)
    fun buildAndLaunchPreview(files: Map<String, FabushiStudioFileInput>): FabushiPreviewInstallResult {
        val fappBytes = buildPreviewPackage(files)
        return installPreview(fappBytes)
    }

    @Throws(FabushiAppCoreException::class)
    fun computeTreeDiff(
        oldFiles: Map<String, FabushiStudioFileInput>,
        newFiles: Map<String, FabushiStudioFileInput>,
    ): FabushiUpgradeDiffReport {
        val raw = core.computeTreeDiffJson(encodeFilesMap(oldFiles), encodeFilesMap(newFiles))
        return json.decodeFromString(raw)
    }

    @Throws(FabushiAppCoreException::class)
    fun bumpManifestVersion(
        manifestJson: String,
        bumpKind: FabushiSemVerBumpKind,
        releaseNotes: String? = null,
    ): FabushiManifestBumpResult {
        val raw = core.bumpManifestVersionJson(manifestJson, bumpKind.wireValue, releaseNotes)
        return json.decodeFromString(raw)
    }

    @Throws(FabushiAppCoreException::class)
    fun runPreflight(fappBytes: ByteArray): FabushiPreflightReport {
        val raw = core.runPreflightFappJson(fappBytes)
        return json.decodeFromString(raw)
    }

    @Throws(FabushiAppCoreException::class)
    fun generateDeveloperSigningKey(): FabushiDeveloperSigningKeyMaterial {
        val raw = core.generateDeveloperSigningKeyJson()
        return json.decodeFromString(raw)
    }

    @Throws(FabushiAppCoreException::class)
    fun deriveDeveloperPublicKey(signingKeyHex: String): FabushiDeveloperPublicKeyInfo {
        val raw = core.deriveDeveloperPublicKeyJson(signingKeyHex)
        return json.decodeFromString(raw)
    }

    fun encodeFilesMap(files: Map<String, FabushiStudioFileInput>): String {
        val wire = LinkedHashMap<String, Map<String, String>>(files.size)
        for ((path, input) in files) {
            wire[path] = input.toWireEntry()
        }
        return json.encodeToString(wire)
    }
}
