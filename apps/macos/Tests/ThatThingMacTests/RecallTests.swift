import XCTest

@testable import ThatThingMac

final class RecallTests: XCTestCase {
    @MainActor
    func testRecallKeepsTheHighlightAndNeverSubstitutesThePageTitle() throws {
        let client = DaemonClient(baseURLString: "http://127.0.0.1:9")
        let app = AppModel(client: client)
        app.ask.text = "unfinished"
        let text = "I've spent almost 5 years implementing AI and automation for just under 100 companies. AI budgets are set for 2027."
        var context = GrabbedContext(
            url: "https://x.com/sample/status/123", title: "Luke Pierce on X", text: "unrelated", sourceApp: "Browser", selectedText: text)
        let model = RecallModel(client: client, context: context)
        XCTAssertEqual(model.selection, text)
        XCTAssertEqual(model.payload().content, "> " + text)
        XCTAssertEqual(model.payload().sourceUrl, context.url)
        XCTAssertTrue(model.payload().skipEnrich == true)
        XCTAssertEqual(app.ask.text, "unfinished")
        XCTAssertFalse(model.agent.answering)
        let query = RecallModel.query(for: text)
        XCTAssertTrue(query.contains("automation") && !query.contains("luke"))
        let hits = try JSONDecoder().decode(
            [SearchHit].self,
            from: Data(
                #"[{"id":"same","title":"AI automation for companies"},{"id":"off-topic","title":"AI code review"},{"id":"other","title":"AI automation for companies in 2027"}]"#
                    .utf8))
        XCTAssertEqual(RecallModel.matches(hits, query: query, excluding: "same").map(\.id), ["other"])
        context.selectedText = nil
        let page = RecallModel(client: client, context: context)
        XCTAssertEqual(page.selection, "")
        XCTAssertFalse(page.canAsk)
        page.savedPage = hits.first
        XCTAssertTrue(page.canAsk)
        XCTAssertFalse(page.canSave)
    }

    @MainActor
    func testShortcutPersistenceAndConflictChecks() throws {
        let suite = "app.thatthing.tests." + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        XCTAssertEqual(ShortcutAction.recallContext.saved(in: defaults), .recallContext)
        XCTAssertEqual(HotkeyShortcut.recallContext.modifiers.nonzeroBitCount, 1)
        ShortcutAction.recallContext.save(.captureFallback, in: defaults)
        XCTAssertEqual(ShortcutAction.recallContext.saved(in: defaults), .captureFallback)
        XCTAssertEqual(ShortcutAction.capture.saved(in: defaults), .capture)
        let app = AppModel(client: DaemonClient(baseURLString: "http://127.0.0.1:9"))
        XCTAssertEqual(app.conflict(for: .recallContext, shortcut: app.captureShortcut), .capture)
        XCTAssertNil(app.conflict(for: .recallContext, shortcut: app.shortcut(.recallContext)))
    }

    @MainActor
    func testPanelAnchorStaysOnCurrentDisplay() {
        let bounds = CGRect(x: -1400, y: 40, width: 1400, height: 850)
        for point in [CGPoint(x: -1380, y: 55), CGPoint(x: -3, y: 889)] {
            let anchor = RecallController.position(mouse: point, bounds: bounds)
            XCTAssertTrue(bounds.contains(CGRect(x: anchor.x, y: anchor.y - 410, width: 472, height: 410)))
        }
    }

    @MainActor
    func testFollowupExcludesFailedAndInterruptedAnswersAndCapsHistory() async {
        let model = AskModel(client: DaemonClient(baseURLString: "http://127.0.0.1:9"))
        model.history = (1...6).map {
            AskTurn(question: "Q\($0)", answer: "A\($0)", sources: [], harness: nil, error: $0 == 5 ? "failed" : nil, interrupted: $0 == 6)
        }
        XCTAssertEqual(model.conversation.map(\.question), ["Q2", "Q3", "Q4"])
        model.backHome()
        XCTAssertTrue(model.conversation.isEmpty)
    }

    func testPermissionsPreserveNamedSpacesAndIndependentDeleteAccess() throws {
        let data = Data(#"{"read":true,"write":true,"delete":false,"video":true,"profile":"none","spaces":["building","reading"]}"#.utf8)
        let rule = try JSONDecoder().decode(AgentRule.self, from: data)
        XCTAssertEqual(
            rule.arguments(for: "codex"),
            [
                "set", "codex", "--read", "on", "--write", "on", "--delete", "off",
                "--video", "on", "--profile-access", "none", "--spaces", "building,reading",
            ])
        XCTAssertEqual(AgentRule().arguments(for: "default").last, "--all-spaces")
    }

    func testSearchAnchorDecoding() throws {
        let data = Data(#"{"id":"a","snippet":"The start","source_anchor":{"line":3,"end_line":4,"seconds":125}}"#.utf8)
        let hit = try JSONDecoder().decode(SearchHit.self, from: data)
        XCTAssertEqual(hit.sourceAnchor?.endLine, 4)
        XCTAssertEqual(hit.sourceAnchor?.label, "2:05")
    }

    func testOfflineShareKeepsIntentAndRejectsMismatchedIdentity() async throws {
        let temp = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: temp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: temp) }
        let id = UUID()
        let file = temp.appendingPathComponent("\(id.uuidString).thatthingcapture")
        let data = Data(
            """
            {"id":"\(id.uuidString)","version":1,"content":"A quote","createdAt":"2026-10-01T12:00:00Z",
             "intent":"My talk","sourceURL":"https://example.org/paper"}
            """.utf8)
        try data.write(to: file)
        let payload = try await MobileEnvelope.load(file)
        XCTAssertEqual(payload.mobileId, id.uuidString)
        XCTAssertEqual(payload.intent, "My talk")
        XCTAssertEqual(payload.sourceUrl, "https://example.org/paper")
        XCTAssertEqual(payload.skipEnrich, true)
        let bad = temp.appendingPathComponent("different.thatthingcapture")
        try data.write(to: bad)
        do {
            _ = try await MobileEnvelope.load(bad)
            XCTFail("Accepted a mismatched share")
        } catch { XCTAssertTrue(error is CocoaError) }
    }
}
