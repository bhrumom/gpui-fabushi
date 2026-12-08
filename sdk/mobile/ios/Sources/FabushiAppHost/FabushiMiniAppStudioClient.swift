import Foundation

// MARK: - Canonical Mobile Studio DTOs (aligned 1:1 with `fabushi_harness::apps::{mobile_ffi, repo, preflight, repo_vault}`)

/// File entry encoded for Rust Core `build_and_sign_fapp_from_tree` and `compute_tree_diff_json`.
public enum FabushiStudioFileInput: Sendable, Equatable {
    case text(String)
    case binary(Data)

    fileprivate var wirePayload: [String: String] {
        switch self {
        case .text(let content):
            return ["text": content]
        case .binary(let data):
            return ["base64": data.base64EncodedString()]
        }
    }
}

/// SemVer increment level matching `fabushi_harness::apps::repo::SemVerBumpKind`.
public enum FabushiSemVerBumpKind: String, Codable, Sendable, Equatable, CaseIterable, Identifiable {
    case patch
    case minor
    case major

    public var id: String { rawValue }

    public var displayTitle: String {
        switch self {
        case .patch: return "Patch"
        case .minor: return "Minor"
        case .major: return "Major"
        }
    }
}

/// Result returned by `FabushiMobileAppCore::install_preview_package`.
public struct FabushiPreviewInstallResult: Codable, Sendable, Equatable, Identifiable {
    public var id: String { "\(appId)@\(version)" }
    public let appId: String
    public let sourceAppId: String?
    public let slug: String
    public let version: String
    public let previewLaunchUrl: String
    public let hasDeclarativeUi: Bool
    public let hasWebUi: Bool

    /// Relative entry path extracted from `previewLaunchUrl` for `FabushiWebViewHost`.
    public var entryPath: String {
        guard let url = URL(string: previewLaunchUrl) else {
            return "ui/web/index.html"
        }
        let cleaned = url.path.hasPrefix("/") ? String(url.path.dropFirst()) : url.path
        return cleaned.isEmpty ? "ui/web/index.html" : cleaned
    }

    public init(
        appId: String,
        sourceAppId: String? = nil,
        slug: String,
        version: String,
        previewLaunchUrl: String,
        hasDeclarativeUi: Bool,
        hasWebUi: Bool
    ) {
        self.appId = appId
        self.sourceAppId = sourceAppId
        self.slug = slug
        self.version = version
        self.previewLaunchUrl = previewLaunchUrl
        self.hasDeclarativeUi = hasDeclarativeUi
        self.hasWebUi = hasWebUi
    }
}

/// Matches `fabushi_harness::apps::repo::MiniAppFileChangeKind`.
public enum FabushiFileChangeKind: String, Codable, Sendable, Equatable {
    case added
    case modified
    case removed
}

/// Matches `fabushi_harness::apps::repo::MiniAppFileDiff`.
public struct FabushiTreeFileDiff: Codable, Sendable, Equatable, Identifiable {
    public var id: String { path }
    public let path: String
    public let kind: FabushiFileChangeKind
    public let oldSha256: String?
    public let newSha256: String?
    public let isBinary: Bool
    public let unifiedDiff: String?
    public let linesAdded: Int
    public let linesRemoved: Int

    public init(
        path: String,
        kind: FabushiFileChangeKind,
        oldSha256: String? = nil,
        newSha256: String? = nil,
        isBinary: Bool = false,
        unifiedDiff: String? = nil,
        linesAdded: Int = 0,
        linesRemoved: Int = 0
    ) {
        self.path = path
        self.kind = kind
        self.oldSha256 = oldSha256
        self.newSha256 = newSha256
        self.isBinary = isBinary
        self.unifiedDiff = unifiedDiff
        self.linesAdded = linesAdded
        self.linesRemoved = linesRemoved
    }
}

/// Matches `fabushi_harness::apps::repo::MiniAppUpgradeDiffReport`.
public struct FabushiUpgradeDiffReport: Codable, Sendable, Equatable {
    public let oldTreeSha256: String
    public let newTreeSha256: String
    public let files: [FabushiTreeFileDiff]
    public let addedFiles: [String]
    public let modifiedFiles: [String]
    public let removedFiles: [String]
    public let totalLinesAdded: Int
    public let totalLinesRemoved: Int
    public let permissionDiff: FabushiPermissionDiffReport?
    public let suggestedReleaseNotes: String

    public init(
        oldTreeSha256: String,
        newTreeSha256: String,
        files: [FabushiTreeFileDiff] = [],
        addedFiles: [String] = [],
        modifiedFiles: [String] = [],
        removedFiles: [String] = [],
        totalLinesAdded: Int = 0,
        totalLinesRemoved: Int = 0,
        permissionDiff: FabushiPermissionDiffReport? = nil,
        suggestedReleaseNotes: String = ""
    ) {
        self.oldTreeSha256 = oldTreeSha256
        self.newTreeSha256 = newTreeSha256
        self.files = files
        self.addedFiles = addedFiles
        self.modifiedFiles = modifiedFiles
        self.removedFiles = removedFiles
        self.totalLinesAdded = totalLinesAdded
        self.totalLinesRemoved = totalLinesRemoved
        self.permissionDiff = permissionDiff
        self.suggestedReleaseNotes = suggestedReleaseNotes
    }
}

/// Result returned by `FabushiMobileAppCore::bump_manifest_version_json`.
public struct FabushiManifestBumpResult: Codable, Sendable, Equatable {
    public let previousVersion: String
    public let newVersion: String
    public let releaseNotes: String
    public let manifestJson: String

    public init(
        previousVersion: String,
        newVersion: String,
        releaseNotes: String,
        manifestJson: String
    ) {
        self.previousVersion = previousVersion
        self.newVersion = newVersion
        self.releaseNotes = releaseNotes
        self.manifestJson = manifestJson
    }
}

/// Matches `fabushi_harness::apps::preflight::PreflightFinding`.
public struct FabushiPreflightFinding: Codable, Sendable, Equatable, Identifiable {
    public var id: String { "\(code):\(path ?? ""):\(message)" }
    public let code: String
    public let severity: String
    public let path: String?
    public let message: String
    public let fixHint: String?

    public init(
        code: String,
        severity: String,
        path: String? = nil,
        message: String,
        fixHint: String? = nil
    ) {
        self.code = code
        self.severity = severity
        self.path = path
        self.message = message
        self.fixHint = fixHint
    }
}

/// Matches `fabushi_harness::apps::preflight::PreflightReport`.
public struct FabushiPreflightReport: Codable, Sendable, Equatable {
    public let passed: Bool
    public let distributionKind: String
    public let contentSha256: String
    public let reportHash: String
    public let blockers: [FabushiPreflightFinding]
    public let warnings: [FabushiPreflightFinding]
    public let inspectedFiles: [String]
    public let estimatedInputTokens: Int
    public let estimatedOutputTokens: Int
    public let summary: String

    public init(
        passed: Bool,
        distributionKind: String = "fappBundle",
        contentSha256: String,
        reportHash: String,
        blockers: [FabushiPreflightFinding] = [],
        warnings: [FabushiPreflightFinding] = [],
        inspectedFiles: [String] = [],
        estimatedInputTokens: Int = 0,
        estimatedOutputTokens: Int = 0,
        summary: String = ""
    ) {
        self.passed = passed
        self.distributionKind = distributionKind
        self.contentSha256 = contentSha256
        self.reportHash = reportHash
        self.blockers = blockers
        self.warnings = warnings
        self.inspectedFiles = inspectedFiles
        self.estimatedInputTokens = estimatedInputTokens
        self.estimatedOutputTokens = estimatedOutputTokens
        self.summary = summary
    }
}

/// Matches `fabushi_harness::apps::repo_vault::DeveloperSigningKeyVaultRecord` for iOS Keychain
/// and client-side E2EE `UserVault` sync (`developer_keys / fabushi_miniapp_ed25519_v1`).
public struct FabushiDeveloperSigningKeyMaterial: Codable, Sendable, Equatable, CustomDebugStringConvertible {
    public static let userVaultCategory = "developer_keys"
    public static let userVaultItemName = "fabushi_miniapp_ed25519_v1"

    public let schemaVersion: Int
    public let keyId: String
    public let publicKeyHex: String
    public let signingKeyHex: String
    public let createdAt: String

    public var debugDescription: String {
        "FabushiDeveloperSigningKeyMaterial(schemaVersion: \(schemaVersion), keyId: \(keyId), publicKeyHex: \(publicKeyHex), signingKeyHex: <redacted>, createdAt: \(createdAt))"
    }

    public init(
        schemaVersion: Int = 1,
        keyId: String,
        publicKeyHex: String,
        signingKeyHex: String,
        createdAt: String
    ) {
        self.schemaVersion = schemaVersion
        self.keyId = keyId
        self.publicKeyHex = publicKeyHex
        self.signingKeyHex = signingKeyHex
        self.createdAt = createdAt
    }
}

/// Matches `FabushiMobileAppCore::derive_developer_public_key_json` output.
public struct FabushiDeveloperPublicKeyInfo: Codable, Sendable, Equatable {
    public let keyId: String
    public let publicKeyHex: String

    public init(keyId: String, publicKeyHex: String) {
        self.keyId = keyId
        self.publicKeyHex = publicKeyHex
    }
}

/// Revision checkpoint summary aligned 1:1 with `MiniAppRevisionDto` (`/api/v1/fabushi/apps/{id}/repo/revisions`).
public struct FabushiStudioRevisionSummary: Codable, Sendable, Equatable, Identifiable {
    public var id: String { revId }
    public let revId: String
    public let appId: String
    public let parentRevId: String?
    public let branch: String
    public let message: String
    public let authorKind: String
    public let treeSha256: String
    public let fileCount: Int
    public let releaseVersion: String?
    public let releaseChannel: String?
    public let createdAt: String

    public init(
        revId: String,
        appId: String,
        parentRevId: String? = nil,
        branch: String = "main",
        message: String,
        authorKind: String = "user",
        treeSha256: String = "",
        fileCount: Int = 0,
        releaseVersion: String? = nil,
        releaseChannel: String? = nil,
        createdAt: String = ""
    ) {
        self.revId = revId
        self.appId = appId
        self.parentRevId = parentRevId
        self.branch = branch
        self.message = message
        self.authorKind = authorKind
        self.treeSha256 = treeSha256
        self.fileCount = fileCount
        self.releaseVersion = releaseVersion
        self.releaseChannel = releaseChannel
        self.createdAt = createdAt
    }
}

// MARK: - High-Level Typed Mobile Studio Client

/// Typed Swift client wrapping the pure-Rust mobile authoring, isolated preview, offline diff,
/// SemVer auto-bump, Stage-1 SAST preflight, and Ed25519 developer key APIs on `FabushiMobileAppCore`.
///
/// Zero `git` binary dependency; 100% Apple App Store Guideline 3.3.2 compliant.
public final class FabushiMiniAppStudioClient: Sendable {
    public let core: any FabushiMobileAppCoreProtocol

    public init(core: any FabushiMobileAppCoreProtocol) {
        self.core = core
    }

    public func installPreview(fappBytes: Data) throws -> FabushiPreviewInstallResult {
        let raw = try core.installPreviewPackage(fappBytes: fappBytes)
        return try Self.decodeJson(FabushiPreviewInstallResult.self, from: raw)
    }

    public func buildPreviewPackage(files: [String: FabushiStudioFileInput]) throws -> Data {
        let filesJson = try Self.encodeFilesMap(files)
        return try core.buildAndSignFappFromTree(filesJson: filesJson, signingKeyHex: nil, forStore: false)
    }

    public func buildAndSignPackage(
        files: [String: FabushiStudioFileInput],
        signingKeyHex: String?,
        forStore: Bool
    ) throws -> Data {
        let filesJson = try Self.encodeFilesMap(files)
        return try core.buildAndSignFappFromTree(
            filesJson: filesJson,
            signingKeyHex: signingKeyHex,
            forStore: forStore
        )
    }

    public func buildAndLaunchPreview(files: [String: FabushiStudioFileInput]) throws -> FabushiPreviewInstallResult {
        let fappBytes = try buildPreviewPackage(files: files)
        return try installPreview(fappBytes: fappBytes)
    }

    public func computeTreeDiff(
        oldFiles: [String: FabushiStudioFileInput],
        newFiles: [String: FabushiStudioFileInput]
    ) throws -> FabushiUpgradeDiffReport {
        let oldJson = try Self.encodeFilesMap(oldFiles)
        let newJson = try Self.encodeFilesMap(newFiles)
        let raw = try core.computeTreeDiffJson(oldFilesJson: oldJson, newFilesJson: newJson)
        return try Self.decodeJson(FabushiUpgradeDiffReport.self, from: raw)
    }

    public func bumpManifestVersion(
        manifestJson: String,
        bumpKind: FabushiSemVerBumpKind,
        releaseNotes: String? = nil
    ) throws -> FabushiManifestBumpResult {
        let raw = try core.bumpManifestVersionJson(
            manifestJson: manifestJson,
            bumpKind: bumpKind.rawValue,
            releaseNotes: releaseNotes
        )
        return try Self.decodeJson(FabushiManifestBumpResult.self, from: raw)
    }

    public func runPreflight(fappBytes: Data) throws -> FabushiPreflightReport {
        let raw = try core.runPreflightFappJson(fappBytes: fappBytes)
        return try Self.decodeJson(FabushiPreflightReport.self, from: raw)
    }

    public func generateDeveloperSigningKey() throws -> FabushiDeveloperSigningKeyMaterial {
        let raw = try core.generateDeveloperSigningKeyJson()
        return try Self.decodeJson(FabushiDeveloperSigningKeyMaterial.self, from: raw)
    }

    public func deriveDeveloperPublicKey(signingKeyHex: String) throws -> FabushiDeveloperPublicKeyInfo {
        let raw = try core.deriveDeveloperPublicKeyJson(signingKeyHex: signingKeyHex)
        return try Self.decodeJson(FabushiDeveloperPublicKeyInfo.self, from: raw)
    }

    public static func encodeFilesMap(_ files: [String: FabushiStudioFileInput]) throws -> String {
        var wireMap: [String: [String: String]] = [:]
        wireMap.reserveCapacity(files.count)
        for (path, entry) in files {
            wireMap[path] = entry.wirePayload
        }
        let data = try JSONEncoder().encode(wireMap)
        guard let str = String(data: data, encoding: .utf8) else {
            throw FabushiAppCoreError.runtimeError("Failed to encode files map as UTF-8 JSON")
        }
        return str
    }

    private static func decodeJson<T: Decodable>(_ type: T.Type, from raw: String) throws -> T {
        guard let data = raw.data(using: .utf8) else {
            throw FabushiAppCoreError.runtimeError("Invalid UTF-8 JSON payload from Rust Core")
        }
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw FabushiAppCoreError.runtimeError("Failed to decode \(type): \(error.localizedDescription)")
        }
    }
}
