import Foundation
import Combine

#if canImport(FabushiAppCoreFFI)
import FabushiAppCoreFFI
#endif

// MARK: - Canonical Wire DTOs (aligned 1:1 with `fabushi_harness::apps::{mobile_ffi, installer}`)

/// Verified offline asset returned by Rust Core `FabushiMobileAppCore::resolve_asset`.
public struct FabushiMobileAssetPayload: Sendable, Equatable {
    public let bytes: Data
    public let mimeType: String
    public let cspHeader: String
    public let sha256: String

    public init(bytes: Data, mimeType: String, cspHeader: String, sha256: String) {
        self.bytes = bytes
        self.mimeType = mimeType
        self.cspHeader = cspHeader
        self.sha256 = sha256
    }
}

public struct FabushiTrustTierChange: Codable, Sendable, Equatable {
    public let from: String
    public let to: String
    public let downgraded: Bool

    public init(from: String, to: String, downgraded: Bool) {
        self.from = from
        self.to = to
        self.downgraded = downgraded
    }
}

/// Permission Diff Gate report returned on `.fapp` upgrades (`PermissionDiffReport`).
public struct FabushiPermissionDiffReport: Codable, Sendable, Equatable, Identifiable {
    public var id: String { "\(appId):\(fromVersion)->\(toVersion)" }
    public let appId: String
    public let fromVersion: String
    public let toVersion: String
    public let addedRequired: [String]
    public let addedOptional: [String]
    public let removedCapabilities: [String]
    public let addedHosts: [String]
    public let removedHosts: [String]
    public let trustTierChanged: FabushiTrustTierChange?
    public let requiresUserApproval: Bool

    public init(
        appId: String,
        fromVersion: String,
        toVersion: String,
        addedRequired: [String] = [],
        addedOptional: [String] = [],
        removedCapabilities: [String] = [],
        addedHosts: [String] = [],
        removedHosts: [String] = [],
        trustTierChanged: FabushiTrustTierChange? = nil,
        requiresUserApproval: Bool
    ) {
        self.appId = appId
        self.fromVersion = fromVersion
        self.toVersion = toVersion
        self.addedRequired = addedRequired
        self.addedOptional = addedOptional
        self.removedCapabilities = removedCapabilities
        self.addedHosts = addedHosts
        self.removedHosts = removedHosts
        self.trustTierChanged = trustTierChanged
        self.requiresUserApproval = requiresUserApproval
    }
}

/// Matches `fabushi_harness::apps::installer::CrashDecision` (`camelCase` JSON).
public struct FabushiCrashDecision: Codable, Sendable, Equatable {
    public let appId: String
    public let crashCountInWindow: Int
    public let threshold: Int
    public let quarantined: Bool
    public let status: String
    public let canRollback: Bool
    public let reason: String

    public init(
        appId: String,
        crashCountInWindow: Int,
        threshold: Int,
        quarantined: Bool,
        status: String,
        canRollback: Bool,
        reason: String
    ) {
        self.appId = appId
        self.crashCountInWindow = crashCountInWindow
        self.threshold = threshold
        self.quarantined = quarantined
        self.status = status
        self.canRollback = canRollback
        self.reason = reason
    }
}

/// Matches `fabushi_harness::apps::installer::InstalledAppRecord` (`camelCase` JSON).
public struct FabushiInstalledAppRecord: Codable, Sendable, Equatable, Identifiable {
    public var id: String { appId }
    public let appId: String
    public let slug: String
    public let name: String
    public let version: String
    public let previousVersion: String?
    public let activeSlot: String
    public let previousSlot: String?
    public let packageSha256: String
    public let trustTier: String
    public let status: String
    public let quarantineReason: String?
    public let grantedCapabilities: [String]

    public var isQuarantined: Bool {
        status == "quarantined" || status == "safeDisabled"
    }

    public init(
        appId: String,
        slug: String = "",
        name: String,
        version: String,
        previousVersion: String? = nil,
        activeSlot: String,
        previousSlot: String? = nil,
        packageSha256: String = "",
        trustTier: String,
        status: String = "active",
        quarantineReason: String? = nil,
        grantedCapabilities: [String] = []
    ) {
        self.appId = appId
        self.slug = slug
        self.name = name
        self.version = version
        self.previousVersion = previousVersion
        self.activeSlot = activeSlot
        self.previousSlot = previousSlot
        self.packageSha256 = packageSha256
        self.trustTier = trustTier
        self.status = status
        self.quarantineReason = quarantineReason
        self.grantedCapabilities = grantedCapabilities
    }
}

/// Envelope returned by `FabushiMobileAppCore::get_declarative_ui`.
public struct FabushiDeclarativeUiEnvelope: Codable, Sendable, Equatable {
    public let appId: String
    public let version: String
    public let sha256: String
    public let schema: MiniAppUiSchema
}

public enum FabushiAppCoreError: Error, LocalizedError, Equatable, Sendable {
    case ffiNotLinked
    case invalidArgument(String)
    case permissionDiffRequired(FabushiPermissionDiffReport)
    case appNotFound(String)
    case appQuarantined(String)
    case integrityFailed(String)
    case storageError(String)
    case runtimeError(String)

    public var errorDescription: String? {
        switch self {
        case .ffiNotLinked:
            return "FabushiAppCoreFFI XCFramework is not linked; Rust Core operations fail closed."
        case .invalidArgument(let msg):
            return "Invalid argument: \(msg)"
        case .permissionDiffRequired(let diff):
            return "Upgrade for \(diff.appId) (\(diff.fromVersion) -> \(diff.toVersion)) requires user approval."
        case .appNotFound(let msg):
            return "App or asset not found: \(msg)"
        case .appQuarantined(let msg):
            return "App quarantined by circuit breaker: \(msg)"
        case .integrityFailed(let msg):
            return "Package/asset integrity verification failed: \(msg)"
        case .storageError(let msg):
            return "Local-first storage error: \(msg)"
        case .runtimeError(let msg):
            return "Rust Core runtime error: \(msg)"
        }
    }
}

// MARK: - UniFFI Core Protocol (1:1 with `sdk/mobile/uniffi/fabushi_app_core.udl`)

/// Thread-safe protocol matching `fabushi_harness::apps::mobile_ffi::FabushiMobileAppCore`.
///
/// Strictly compliant with App Store Guideline 3.3.2:
/// - Zero JIT compilation or dynamic native executable downloads.
/// - Portable logic executes in the bounded Rust Core sandbox.
/// - Web UI renders inside Apple's system `WKWebView` over `fabushi-app://`.
public protocol FabushiMobileAppCoreProtocol: Sendable {
    func addTrustedPublicKey(keyId: String, publicKeyHex: String) throws
    func setAllowLocalDev(_ allow: Bool)
    func setOfflineMode(_ offline: Bool)
    func inspectPackage(fappBytes: Data) throws -> String
    func installPackage(fappBytes: Data, approvedDiff: Bool) throws -> String
    func rollbackApp(appId: String) throws -> String
    func uninstallApp(appId: String, purgeData: Bool) throws -> Bool
    func listInstalledApps() throws -> String
    func resolveAsset(appId: String, relPath: String) throws -> FabushiMobileAssetPayload
    func dispatchBridgeRpc(appId: String, requestJson: String) throws -> String
    func getDeclarativeUi(appId: String) throws -> String
    func exportSyncDeltas(appId: String, sinceRev: UInt64) throws -> String
    func mergeSyncDeltas(appId: String, batchJson: String) throws -> String
    func recordAppCrash(appId: String, reason: String) throws -> String
    func installPreviewPackage(fappBytes: Data) throws -> String
    func buildAndSignFappFromTree(filesJson: String, signingKeyHex: String?, forStore: Bool) throws -> Data
    func computeTreeDiffJson(oldFilesJson: String, newFilesJson: String) throws -> String
    func bumpManifestVersionJson(manifestJson: String, bumpKind: String, releaseNotes: String?) throws -> String
    func runPreflightFappJson(fappBytes: Data) throws -> String
    func generateDeveloperSigningKeyJson() throws -> String
    func deriveDeveloperPublicKeyJson(signingKeyHex: String) throws -> String
}

// MARK: - Production UniFFI Adapter (Fail-Closed when XCFramework is unlinked)

/// Bridges Swift directly to the UniFFI-generated `FabushiMobileAppCore` Rust handle.
public final class FabushiUniFFIAppCoreAdapter: FabushiMobileAppCoreProtocol, @unchecked Sendable {
    public let dataDir: String
    public let platform: String

    #if canImport(FabushiAppCoreFFI)
    private let core: FabushiMobileAppCore
    #endif

    public init(dataDir: String, platform: String = "ios") throws {
        self.dataDir = dataDir
        self.platform = platform
        #if canImport(FabushiAppCoreFFI)
        do {
            self.core = try FabushiMobileAppCore(dataDir: dataDir, platform: platform)
        } catch {
            throw Self.mapFfiError(error)
        }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func addTrustedPublicKey(keyId: String, publicKeyHex: String) throws {
        #if canImport(FabushiAppCoreFFI)
        do { try core.addTrustedPublicKey(keyId: keyId, publicKeyHex: publicKeyHex) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func setAllowLocalDev(_ allow: Bool) {
        #if canImport(FabushiAppCoreFFI)
        core.setAllowLocalDev(allow: allow)
        #endif
    }

    public func setOfflineMode(_ offline: Bool) {
        #if canImport(FabushiAppCoreFFI)
        core.setOfflineMode(offline: offline)
        #endif
    }

    public func inspectPackage(fappBytes: Data) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.inspectPackage(fappBytes: fappBytes) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func installPackage(fappBytes: Data, approvedDiff: Bool) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.installPackage(fappBytes: fappBytes, approvedDiff: approvedDiff) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func rollbackApp(appId: String) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.rollbackApp(appId: appId) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func uninstallApp(appId: String, purgeData: Bool) throws -> Bool {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.uninstallApp(appId: appId, purgeData: purgeData) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func listInstalledApps() throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.listInstalledApps() }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func resolveAsset(appId: String, relPath: String) throws -> FabushiMobileAssetPayload {
        #if canImport(FabushiAppCoreFFI)
        do {
            let payload = try core.resolveAsset(appId: appId, relPath: relPath)
            return FabushiMobileAssetPayload(
                bytes: payload.bytes,
                mimeType: payload.mimeType,
                cspHeader: payload.cspHeader,
                sha256: payload.sha256
            )
        } catch {
            throw Self.mapFfiError(error)
        }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func dispatchBridgeRpc(appId: String, requestJson: String) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.dispatchBridgeRpc(appId: appId, requestJson: requestJson) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func getDeclarativeUi(appId: String) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.getDeclarativeUi(appId: appId) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func exportSyncDeltas(appId: String, sinceRev: UInt64) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.exportSyncDeltas(appId: appId, sinceRev: sinceRev) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func mergeSyncDeltas(appId: String, batchJson: String) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.mergeSyncDeltas(appId: appId, batchJson: batchJson) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func recordAppCrash(appId: String, reason: String) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.recordAppCrash(appId: appId, reason: reason) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func installPreviewPackage(fappBytes: Data) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.installPreviewPackage(fappBytes: fappBytes) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func buildAndSignFappFromTree(
        filesJson: String,
        signingKeyHex: String?,
        forStore: Bool
    ) throws -> Data {
        #if canImport(FabushiAppCoreFFI)
        do {
            return try core.buildAndSignFappFromTree(
                filesJson: filesJson,
                signingKeyHex: signingKeyHex,
                forStore: forStore
            )
        } catch {
            throw Self.mapFfiError(error)
        }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func computeTreeDiffJson(oldFilesJson: String, newFilesJson: String) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.computeTreeDiffJson(oldFilesJson: oldFilesJson, newFilesJson: newFilesJson) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func bumpManifestVersionJson(
        manifestJson: String,
        bumpKind: String,
        releaseNotes: String?
    ) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do {
            return try core.bumpManifestVersionJson(
                manifestJson: manifestJson,
                bumpKind: bumpKind,
                releaseNotes: releaseNotes
            )
        } catch {
            throw Self.mapFfiError(error)
        }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func runPreflightFappJson(fappBytes: Data) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.runPreflightFappJson(fappBytes: fappBytes) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func generateDeveloperSigningKeyJson() throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.generateDeveloperSigningKeyJson() }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    public func deriveDeveloperPublicKeyJson(signingKeyHex: String) throws -> String {
        #if canImport(FabushiAppCoreFFI)
        do { return try core.deriveDeveloperPublicKeyJson(signingKeyHex: signingKeyHex) }
        catch { throw Self.mapFfiError(error) }
        #else
        throw FabushiAppCoreError.ffiNotLinked
        #endif
    }

    #if canImport(FabushiAppCoreFFI)
    private static func mapFfiError(_ error: Error) -> FabushiAppCoreError {
        guard let ffiErr = error as? MobileCoreError else {
            return .runtimeError(error.localizedDescription)
        }
        switch ffiErr {
        case .InvalidArgument(let message):
            return .invalidArgument(message)
        case .PermissionDiffRequired(let diffJson):
            if let data = diffJson.data(using: .utf8),
               let report = try? JSONDecoder().decode(FabushiPermissionDiffReport.self, from: data) {
                return .permissionDiffRequired(report)
            }
            return .runtimeError("Permission diff approval required: \(diffJson)")
        case .AppNotFound(let message):
            return .appNotFound(message)
        case .AppQuarantined(let message):
            return .appQuarantined(message)
        case .IntegrityFailed(let message):
            return .integrityFailed(message)
        case .StorageError(let message):
            return .storageError(message)
        case .RuntimeError(let message):
            return .runtimeError(message)
        }
    }
    #endif
}

// MARK: - MainActor Host State Coordinator

@MainActor
public final class FabushiAppHostController: ObservableObject {
    public let core: any FabushiMobileAppCoreProtocol
    public let studio: FabushiMiniAppStudioClient

    @Published public private(set) var installedApps: [FabushiInstalledAppRecord] = []
    @Published public var pendingPermissionDiff: FabushiPermissionDiffReport?
    @Published public private(set) var activePreviewApp: FabushiPreviewInstallResult?
    @Published public private(set) var activeTakeoverAgent: String?
    @Published public private(set) var quarantinedAppIds: Set<String> = []
    @Published public var lastToastMessage: String?
    @Published public var lastErrorMessage: String?

    private var pendingPackageBytes: Data?
    private let decoder = JSONDecoder()

    public init(core: any FabushiMobileAppCoreProtocol) {
        self.core = core
        self.studio = FabushiMiniAppStudioClient(core: core)
    }

    public func refreshInstalledApps() {
        do {
            let json = try core.listInstalledApps()
            if let data = json.data(using: .utf8),
               let apps = try? decoder.decode([FabushiInstalledAppRecord].self, from: data) {
                self.installedApps = apps
                self.quarantinedAppIds = Set(apps.filter { $0.isQuarantined }.map { $0.appId })
            }
        } catch {
            self.lastErrorMessage = error.localizedDescription
        }
    }

    public func loadDeclarativeUi(appId: String) throws -> MiniAppUiSchema {
        let rawJson = try core.getDeclarativeUi(appId: appId)
        guard let data = rawJson.data(using: .utf8) else {
            throw FabushiAppCoreError.runtimeError("Invalid UTF-8 declarative UI payload")
        }
        let envelope = try decoder.decode(FabushiDeclarativeUiEnvelope.self, from: data)
        return envelope.schema
    }

    public func beginInstall(fappBytes: Data) {
        do {
            _ = try core.installPackage(fappBytes: fappBytes, approvedDiff: false)
            self.pendingPackageBytes = nil
            self.pendingPermissionDiff = nil
            refreshInstalledApps()
        } catch FabushiAppCoreError.permissionDiffRequired(let diff) {
            self.pendingPackageBytes = fappBytes
            self.pendingPermissionDiff = diff
        } catch {
            self.lastErrorMessage = error.localizedDescription
        }
    }

    public func approvePendingUpgrade() {
        guard let bytes = pendingPackageBytes else { return }
        do {
            _ = try core.installPackage(fappBytes: bytes, approvedDiff: true)
            self.pendingPackageBytes = nil
            self.pendingPermissionDiff = nil
            refreshInstalledApps()
        } catch {
            self.lastErrorMessage = error.localizedDescription
        }
    }

    public func cancelPendingUpgrade() {
        self.pendingPackageBytes = nil
        self.pendingPermissionDiff = nil
    }

    @discardableResult
    public func installPreview(fappBytes: Data) -> FabushiPreviewInstallResult? {
        do {
            let preview = try studio.installPreview(fappBytes: fappBytes)
            self.activePreviewApp = preview
            self.lastErrorMessage = nil
            return preview
        } catch {
            self.lastErrorMessage = error.localizedDescription
            return nil
        }
    }

    public func clearActivePreview(purgeData: Bool = true) {
        guard let current = activePreviewApp else { return }
        _ = try? core.uninstallApp(appId: current.appId, purgeData: purgeData)
        self.activePreviewApp = nil
    }

    public func rollback(appId: String) {
        do {
            _ = try core.rollbackApp(appId: appId)
            self.quarantinedAppIds.remove(appId)
            refreshInstalledApps()
        } catch {
            self.lastErrorMessage = error.localizedDescription
        }
    }

    public func recordCrash(appId: String, reason: String) {
        do {
            let decisionJson = try core.recordAppCrash(appId: appId, reason: reason)
            if let data = decisionJson.data(using: .utf8),
               let decision = try? decoder.decode(FabushiCrashDecision.self, from: data),
               decision.quarantined {
                self.quarantinedAppIds.insert(appId)
            }
        } catch {
            self.lastErrorMessage = error.localizedDescription
        }
    }

    public func setTakeover(agentName: String?) {
        self.activeTakeoverAgent = agentName
    }

    public func releaseTakeoverToHuman() {
        self.activeTakeoverAgent = nil
    }
}
