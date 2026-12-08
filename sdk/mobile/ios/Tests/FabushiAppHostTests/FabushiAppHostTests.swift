import XCTest
@testable import FabushiAppHost

final class FabushiAppHostTests: XCTestCase {
    func testSchemeHandlerValidatesHostPinningAndRejectsTraversal() {
        let valid = URL(string: "fabushi-app://com.fabushi.global-dharma/ui/web/index.html")!
        let parsed = FabushiAppSchemeHandler.validateAndExtractAssetPath(
            url: valid,
            expectedAppId: "com.fabushi.global-dharma"
        )
        XCTAssertEqual(parsed?.appId, "com.fabushi.global-dharma")
        XCTAssertEqual(parsed?.relPath, "ui/web/index.html")

        let wrongHost = URL(string: "fabushi-app://com.evil.other/ui/web/index.html")!
        XCTAssertNil(
            FabushiAppSchemeHandler.validateAndExtractAssetPath(
                url: wrongHost,
                expectedAppId: "com.fabushi.global-dharma"
            )
        )

        let traversal = URL(string: "fabushi-app://com.fabushi.global-dharma/ui/../secrets.txt")!
        XCTAssertNil(
            FabushiAppSchemeHandler.validateAndExtractAssetPath(
                url: traversal,
                expectedAppId: "com.fabushi.global-dharma"
            )
        )
    }

    func testDeclarativeUiSchemaDecodesAllWidgetKindsAndAliases() throws {
        let json = """
        {
          "title": "Global Dharma",
          "subtitle": "Daily Merit",
          "widgets": [
            { "id": "h1", "kind": "header", "label": "Zen Room" },
            { "id": "m1", "kind": "metric_card", "label": "Merit", "value": "108", "count": 108 },
            { "id": "c1", "kind": "Counter", "label": "Beads", "count": 27, "min": 0, "max": 108 }
          ],
          "main_button": { "text": "Dedicate", "action_id": "dedicate", "is_visible": true, "is_active": true, "is_progress_visible": false, "sends_data": true },
          "copilot_suggestions": ["Summarize streak"]
        }
        """
        let decoded = try JSONDecoder().decode(MiniAppUiSchema.self, from: Data(json.utf8))
        XCTAssertEqual(decoded.title, "Global Dharma")
        XCTAssertEqual(decoded.widgets.count, 3)
        XCTAssertEqual(decoded.widgets[0].kind, .header)
        XCTAssertEqual(decoded.widgets[1].kind, .metricCard)
        XCTAssertEqual(decoded.widgets[2].kind, .counter)
        XCTAssertEqual(decoded.mainButton?.actionId, "dedicate")
    }

    func testSchemeHandlerAcceptsIsolatedPreviewNamespaceAndRejectsCrossOrigin() {
        let previewUrl = URL(string: "fabushi-app://preview.com.fabushi.demo/ui/web/index.html")!
        let parsed = FabushiAppSchemeHandler.validateAndExtractAssetPath(
            url: previewUrl,
            expectedAppId: "preview.com.fabushi.demo"
        )
        XCTAssertEqual(parsed?.appId, "preview.com.fabushi.demo")
        XCTAssertEqual(parsed?.relPath, "ui/web/index.html")

        XCTAssertNil(
            FabushiAppSchemeHandler.validateAndExtractAssetPath(
                url: previewUrl,
                expectedAppId: "com.fabushi.demo"
            )
        )
    }

    func testStudioClientAndDtosRoundTripAndRedactPrivateKey() throws {
        let mockCore = MockMobileCore()
        let studio = FabushiMiniAppStudioClient(core: mockCore)

        let files: [String: FabushiStudioFileInput] = [
            "manifest.json": .text("{}"),
            "assets/icon.png": .binary(Data([0x89, 0x50, 0x4E, 0x47])),
        ]
        let encoded = try FabushiMiniAppStudioClient.encodeFilesMap(files)
        XCTAssertTrue(encoded.contains("\"text\":\"{}\""))
        XCTAssertTrue(encoded.contains("\"base64\":\"iVBORw==\""))

        let preview = try studio.buildAndLaunchPreview(files: files)
        XCTAssertEqual(preview.appId, "preview.com.fabushi.demo")
        XCTAssertEqual(preview.entryPath, "ui/web/index.html")
        XCTAssertTrue(preview.hasWebUi)
        XCTAssertTrue(preview.hasDeclarativeUi)

        let diff = try studio.computeTreeDiff(oldFiles: files, newFiles: files)
        XCTAssertEqual(diff.totalLinesAdded, 3)
        XCTAssertEqual(diff.permissionDiff?.requiresUserApproval, true)
        XCTAssertFalse(diff.suggestedReleaseNotes.isEmpty)

        let bump = try studio.bumpManifestVersion(
            manifestJson: "{}",
            bumpKind: .minor,
            releaseNotes: "Added timeline"
        )
        XCTAssertEqual(bump.previousVersion, "1.0.0")
        XCTAssertEqual(bump.newVersion, "1.1.0")
        XCTAssertEqual(bump.releaseNotes, "Added timeline")

        let preflight = try studio.runPreflight(fappBytes: Data([0x50, 0x4B]))
        XCTAssertTrue(preflight.passed)
        XCTAssertTrue(preflight.blockers.isEmpty)

        let keyMaterial = try studio.generateDeveloperSigningKey()
        XCTAssertEqual(keyMaterial.schemaVersion, 1)
        XCTAssertTrue(keyMaterial.debugDescription.contains("<redacted>"))
        XCTAssertFalse(keyMaterial.debugDescription.contains(keyMaterial.signingKeyHex))

        let derived = try studio.deriveDeveloperPublicKey(signingKeyHex: keyMaterial.signingKeyHex)
        XCTAssertEqual(derived.keyId, keyMaterial.keyId)
        XCTAssertEqual(derived.publicKeyHex, keyMaterial.publicKeyHex)
    }
}

private final class MockMobileCore: FabushiMobileAppCoreProtocol, @unchecked Sendable {
    func addTrustedPublicKey(keyId: String, publicKeyHex: String) throws {}
    func setAllowLocalDev(_ allow: Bool) {}
    func setOfflineMode(_ offline: Bool) {}
    func inspectPackage(fappBytes: Data) throws -> String { "{}" }
    func installPackage(fappBytes: Data, approvedDiff: Bool) throws -> String { "{}" }
    func rollbackApp(appId: String) throws -> String { "{}" }
    func uninstallApp(appId: String, purgeData: Bool) throws -> Bool { true }
    func listInstalledApps() throws -> String { "[]" }
    func resolveAsset(appId: String, relPath: String) throws -> FabushiMobileAssetPayload {
        FabushiMobileAssetPayload(bytes: Data(), mimeType: "text/html", cspHeader: "", sha256: "")
    }
    func dispatchBridgeRpc(appId: String, requestJson: String) throws -> String { "{}" }
    func getDeclarativeUi(appId: String) throws -> String { "{}" }
    func exportSyncDeltas(appId: String, sinceRev: UInt64) throws -> String { "{}" }
    func mergeSyncDeltas(appId: String, batchJson: String) throws -> String { "{}" }
    func recordAppCrash(appId: String, reason: String) throws -> String { "{}" }

    func installPreviewPackage(fappBytes: Data) throws -> String {
        """
        {
          "appId": "preview.com.fabushi.demo",
          "sourceAppId": "com.fabushi.demo",
          "slug": "demo",
          "version": "1.1.0",
          "previewLaunchUrl": "fabushi-app://preview.com.fabushi.demo/ui/web/index.html",
          "hasDeclarativeUi": true,
          "hasWebUi": true
        }
        """
    }

    func buildAndSignFappFromTree(filesJson: String, signingKeyHex: String?, forStore: Bool) throws -> Data {
        Data([0x50, 0x4B, 0x03, 0x04])
    }

    func computeTreeDiffJson(oldFilesJson: String, newFilesJson: String) throws -> String {
        """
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
              "unifiedDiff": "--- a/ui/web/index.html\\n+++ b/ui/web/index.html\\n@@ -1,1 +1,4 @@\\n+<h1>v2</h1>",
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
            "addedOptional": [],
            "removedCapabilities": [],
            "addedHosts": ["api.fabushi.app"],
            "removedHosts": [],
            "requiresUserApproval": true
          },
          "suggestedReleaseNotes": "Updated 1 file(s): ui/web/index.html. Line delta: +3 / -0."
        }
        """
    }

    func bumpManifestVersionJson(manifestJson: String, bumpKind: String, releaseNotes: String?) throws -> String {
        let notes = releaseNotes ?? "Release v1.1.0"
        return """
        {
          "previousVersion": "1.0.0",
          "newVersion": "1.1.0",
          "releaseNotes": "\(notes)",
          "manifestJson": "{\\"version\\":\\"1.1.0\\"}"
        }
        """
    }

    func runPreflightFappJson(fappBytes: Data) throws -> String {
        """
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
        """
    }

    func generateDeveloperSigningKeyJson() throws -> String {
        """
        {
          "schemaVersion": 1,
          "keyId": "dev-ed25519-0123456789abcdef",
          "publicKeyHex": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
          "signingKeyHex": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
          "createdAt": "2026-12-08T00:00:00Z"
        }
        """
    }

    func deriveDeveloperPublicKeyJson(signingKeyHex: String) throws -> String {
        """
        {
          "keyId": "dev-ed25519-0123456789abcdef",
          "publicKeyHex": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        }
        """
    }
}
