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
}
