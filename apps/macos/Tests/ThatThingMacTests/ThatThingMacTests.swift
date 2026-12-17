import XCTest

@testable import ThatThingMac

final class ThatThingMacTests: XCTestCase {
    func testAnswerParserPreservesTabsInFencesAndParsesPipeOptionalTables() {
        let md = """
            ## Findings [1]

            Col A | Col B
            --- | ---
            foo | B\\|C
            tail | D\\|

            ```makefile
            build:
            \tcargo test
            ```
            """
        let blocks = AnswerParser.blocks(md)
        XCTAssertEqual(blocks.count, 3)
        XCTAssertEqual(blocks[0], .heading(level: 2, text: "Findings [1]"))
        XCTAssertEqual(
            blocks[1],
            .table([
                ["Col A", "Col B"],
                ["foo", "B|C"],
                ["tail", "D|"],
            ]))
        XCTAssertEqual(blocks[2], .code(language: "makefile", text: "build:\n\tcargo test"))
    }

    func testAnswerInlineLinksCitationsOutsideCodeInHeadings() {
        let attr = AnswerInline.attributed("See [2] and `[3]`", size: 17.5, weight: 600)
        let links = attr.runs.compactMap { $0.link?.absoluteString }
        XCTAssertEqual(links, ["thatthing-cite://2"])
    }

    func testActivityRowAndHarnessStatusDecoding() throws {
        let activityJSON = """
            {
              "capture_id": "01ABC",
              "access_count": 4,
              "agent_reads": 3,
              "last_agent": "codex",
              "agent_counts": { "claude-code": 2, "codex": 1 }
            }
            """.data(using: .utf8)!
        let row = try JSONDecoder().decode(ActivityRow.self, from: activityJSON)
        XCTAssertEqual(row.captureID, "01ABC")
        XCTAssertEqual(row.agentReads, 3)
        XCTAssertEqual(row.agentCounts["claude-code"], 2)
        XCTAssertEqual(row.agentCounts["codex"], 1)

        let harnessJSON = """
            {
              "id": "t3-code",
              "name": "T3 Code",
              "installed": true,
              "auth_state": "unknown",
              "auth_detail": "endpoint unreachable",
              "supports_ask": false,
              "supports_handoff": true
            }
            """.data(using: .utf8)!
        let h = try JSONDecoder().decode(HarnessStatus.self, from: harnessJSON)
        XCTAssertEqual(h.id, "t3-code")
        XCTAssertEqual(h.authDetail, "endpoint unreachable")
        XCTAssertEqual(HandoffTarget.named("opencode"), "OpenCode")
        XCTAssertEqual(HandoffTarget.named("codex-acp"), "Codex (ACP)")
    }

    func testDiagnosticsLogsJSONLAndRotatesInTempDirectory() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("thatthing-diag-test-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        Diagnostics.log("unit_test_event", level: "info", fields: ["k": "v"], in: dir)
        Diagnostics.flushForTests()

        let appLog = dir.appendingPathComponent("app.jsonl")
        let content = try String(contentsOf: appLog, encoding: .utf8)
        XCTAssertTrue(content.contains("\"event\":\"unit_test_event\""), content)
        XCTAssertTrue(content.contains("\"k\":\"v\""), content)

        Diagnostics.rotateIfOversized(appLog, limit: 1)
        XCTAssertTrue(FileManager.default.fileExists(atPath: appLog.appendingPathExtension("1").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: appLog.path))

        let sink = Diagnostics.makeDaemonLogSink(in: dir, limit: 32)
        let daemonLog = dir.appendingPathComponent("daemon.log")
        let daemonBackup = daemonLog.appendingPathExtension("1")
        try sink.pipe.fileHandleForWriting.write(contentsOf: Data(repeating: 0x41, count: 24))
        let deadline1 = Date().addingTimeInterval(2)
        while Date() < deadline1 && !FileManager.default.fileExists(atPath: daemonLog.path) {
            Thread.sleep(forTimeInterval: 0.02)
        }
        try sink.pipe.fileHandleForWriting.write(contentsOf: Data(repeating: 0x42, count: 24))
        try sink.pipe.fileHandleForWriting.close()
        let deadline2 = Date().addingTimeInterval(2)
        while Date() < deadline2 && !FileManager.default.fileExists(atPath: daemonBackup.path) {
            Thread.sleep(forTimeInterval: 0.02)
        }
        Diagnostics.flushForTests()
        sink.close()

        XCTAssertTrue(FileManager.default.fileExists(atPath: daemonBackup.path), "expected daemon.log.1 after mid-stream rotation")
        XCTAssertEqual(try Data(contentsOf: daemonBackup), Data(repeating: 0x41, count: 24))
        XCTAssertEqual(try Data(contentsOf: daemonLog), Data(repeating: 0x42, count: 24))
    }

    func testProfileResponseDecoding() throws {
        let json = """
            {
              "exists": true,
              "path": "/Users/test/ThatThing/profile.md",
              "updated_at": "2026-12-08T12:00:00Z",
              "content": "# About Me\\n\\n## Focus & Projects\\n- That Thing\\n",
              "char_count": 43,
              "word_count": 7,
              "interview_prompt_version": "v1",
              "interview_prompt": "Call brain_profile_get first.",
              "export_prompt_version": "v2",
              "export_prompt": "Export what you know.",
              "harness_snippet": "Use brain_profile_get.",
              "template": "# About Me\\n"
            }
            """.data(using: .utf8)!
        let profile = try JSONDecoder().decode(ProfileResponse.self, from: json)
        XCTAssertTrue(profile.exists)
        XCTAssertEqual(profile.wordCount, 7)
        XCTAssertEqual(profile.interviewPromptVersion, "v1")
        XCTAssertEqual(profile.exportPromptVersion, "v2")
        XCTAssertEqual(profile.exportPrompt, "Export what you know.")
        XCTAssertTrue(profile.harnessSnippet.contains("brain_profile_get"))
    }

    func testSearchHitLastHandoffSamePageURLZeroRectSVGAndFractionalDates() throws {
        let hitJSON = """
            {
              "id": "01HIT",
              "type": "article",
              "title": "Latency Guide",
              "space": "building",
              "intent": "perf",
              "tags": [],
              "captured_at": "2026-12-08T12:00:00.123456Z",
              "status": "active",
              "pinned": false,
              "score": 1.0,
              "snippet": "",
              "last_handoff": {
                "harness": "t3-code",
                "thread_id": "thr_9",
                "thread_url": "t3code://thread/thr_9",
                "started_at": "2026-12-08T12:05:00.987Z"
              }
            }
            """.data(using: .utf8)!
        let hit = try JSONDecoder().decode(SearchHit.self, from: hitJSON)
        XCTAssertEqual(hit.lastHandoff?.harness, "t3-code")
        XCTAssertEqual(hit.lastHandoff?.threadID, "thr_9")
        XCTAssertNotNil(Format.date("2026-12-08T12:00:00.123456Z"))
        XCTAssertNotNil(Format.date("2026-12-08T12:00:00Z"))

        XCTAssertTrue(PageExtractor.samePageURL("https://www.x.com/alice/status/1/", "http://x.com/alice/status/1#top"))
        XCTAssertFalse(PageExtractor.samePageURL("https://x.com/alice/status/1", "https://x.com/bob/status/2"))
        XCTAssertFalse(PageExtractor.samePageURL("https://youtube.com/watch?v=aaa", "https://youtube.com/watch?v=bbb"))

        let emptyPath = SVGPathShape(d: Icon.note.path).path(in: .zero)
        XCTAssertTrue(emptyPath.isEmpty)

        let decisions = try JSONDecoder().decode(DecisionsSettings.self, from: "{}".data(using: .utf8)!)
        XCTAssertEqual(decisions.linkThreshold, 0.72, accuracy: 1e-6)
    }

    func testFactDetailsReadAsOneLine() throws {
        let decode = { (json: String) in
            try JSONDecoder().decode(CaptureItemResponse.self, from: Data(#"{"frontmatter":\#(json)}"#.utf8)).frontmatter.fact
        }
        let full = try decode(#"{"id":"a","fact":{"source":"chat","confidence":"low","as_of":"2020-01-31"}}"#)
        let label = try XCTUnwrap(full?.label)
        XCTAssertTrue(label.hasPrefix("From chat · low confidence · as of "), label)
        XCTAssertTrue(label.contains("31") && label.contains("2020"), label)
        XCTAssertEqual(try decode(#"{"id":"a","fact":{"confidence":"high"}}"#)?.label, "High confidence")
        XCTAssertNil(try decode(#"{"id":"a","fact":{"supersedes":"b"}}"#)?.label)
        XCTAssertNil(try decode(#"{"id":"a"}"#))
    }

    @MainActor
    func testCaptureModelReplacesStaleAutoContextAndPreservesUserDrafts() {
        let client = DaemonClient(baseURLString: "http://127.0.0.1:9")
        let model = CaptureModel(client: client)

        let drawContext = GrabbedContext(
            url: "https://draw.decocereus.com/",
            title: "Draw",
            text: "https://draw.decocereus.com/",
            sourceApp: "Dew"
        )
        let youtubeContext = GrabbedContext(
            url: "https://www.youtube.com/watch?v=O_zcc6Xl12g",
            title: "All Code Is Slop",
            text: "https://www.youtube.com/watch?v=O_zcc6Xl12g",
            sourceApp: "Dew"
        )

        XCTAssertFalse(model.prepareForOpen(with: drawContext))
        XCTAssertEqual(model.link?.url, drawContext.url)
        XCTAssertEqual(model.link?.initialTitle, "Draw")
        XCTAssertEqual(model.link?.origin, .autoContext)
        XCTAssertFalse(model.hasUserDraft)

        XCTAssertFalse(model.prepareForOpen(with: youtubeContext))
        XCTAssertEqual(model.link?.url, youtubeContext.url)
        XCTAssertEqual(model.link?.initialTitle, "All Code Is Slop")
        XCTAssertEqual(model.payload().captureType, "video")
        XCTAssertEqual(model.payload().title, "All Code Is Slop")

        XCTAssertFalse(model.prepareForOpen(with: nil))
        XCTAssertNil(model.link)
        XCTAssertTrue(model.isEmpty)

        XCTAssertFalse(model.prepareForOpen(with: drawContext))
        model.text = "Review this architecture diagram"
        XCTAssertTrue(model.hasUserDraft)
        XCTAssertTrue(model.prepareForOpen(with: youtubeContext))
        XCTAssertEqual(model.link?.url, drawContext.url)
        XCTAssertEqual(model.text, "Review this architecture diagram")

        model.removeLink()
        XCTAssertNil(model.link)
        XCTAssertTrue(model.prepareForOpen(with: youtubeContext))
        XCTAssertNil(model.link)

        model.text = ""
        XCTAssertFalse(model.hasUserDraft)
        XCTAssertFalse(model.prepareForOpen(with: youtubeContext))
        XCTAssertEqual(model.link?.url, youtubeContext.url)

        model.text = "https://example.com/article"
        XCTAssertEqual(model.text, "")
        XCTAssertEqual(model.link?.url, "https://example.com/article")
        XCTAssertEqual(model.link?.origin, .user)
        XCTAssertTrue(model.hasUserDraft)
        XCTAssertTrue(model.prepareForOpen(with: drawContext))
        XCTAssertEqual(model.link?.url, "https://example.com/article")

        let droppedLink = GrabbedContext.text("https://youtu.be/abc123", sourceApp: "Dropped Link")
        model.apply(droppedLink, origin: .user)
        XCTAssertEqual(model.link?.url, "https://youtu.be/abc123")
        XCTAssertEqual(model.link?.origin, .user)

        let droppedText = GrabbedContext.text("Follow up with agents", sourceApp: "Dropped Text")
        model.apply(droppedText, origin: .user)
        XCTAssertEqual(model.text, "Follow up with agents")

        model.highlight = "Selected snippet"
        model.enterAskView(spaceSlug: "building", captureID: "01CAP")
        XCTAssertEqual(model.view, .ask(spaceSlug: "building", captureID: "01CAP"))
        XCTAssertNil(model.link)
        XCTAssertNil(model.image)
        XCTAssertNil(model.highlight)
        XCTAssertEqual(model.text, "")
        XCTAssertFalse(model.hasUserDraft)

        model.clearDraft()
        model.highlight = "Quote"
        model.attachLink("https://example.com", title: "Example", origin: .autoContext)
        model.image = CaptureImageCard(png: Data([1, 2, 3]), thumbnail: nil, source: "Screenshot", ocrDone: true, origin: .user)
        model.removeLastAttachment()
        XCTAssertNil(model.image)
        XCTAssertNotNil(model.link)
        model.removeLastAttachment()
        XCTAssertNil(model.link)
        XCTAssertNotNil(model.highlight)
        model.removeLastAttachment()
        XCTAssertNil(model.highlight)

        model.clearDraft()
    }

    func testContextGrabberDialectAddressBarAndVisibleAreaRules() {
        XCTAssertEqual(
            ContextGrabber.parseScriptDialect(sdefXML: #"<property name="active tab" code="acTa"/><property name="URL" code="URL "/>"#),
            .activeTabBrowser
        )
        XCTAssertEqual(
            ContextGrabber.parseScriptDialect(sdefXML: #"<property name="current tab" code="cTab"/><property name="URL" code="pURL"/>"#),
            .currentTabBrowser
        )
        XCTAssertEqual(
            ContextGrabber.parseScriptDialect(
                sdefXML: #"<class-extension extends="document"><property name="URL" code="pURL"/></class-extension>"#),
            .documentUrlBrowser
        )
        XCTAssertEqual(ContextGrabber.parseScriptDialect(sdefXML: #"<class name="window"/>"#), .none)

        XCTAssertEqual(
            ContextGrabber.normalizeAddressBarURL("https://www.youtube.com/watch?v=O_zcc6Xl12g"),
            "https://www.youtube.com/watch?v=O_zcc6Xl12g"
        )
        XCTAssertEqual(
            ContextGrabber.normalizeAddressBarURL("youtube.com/watch?v=O_zcc6Xl12g"),
            "https://youtube.com/watch?v=O_zcc6Xl12g"
        )
        XCTAssertEqual(
            ContextGrabber.normalizeAddressBarURL("draw.decocereus.com"),
            "https://draw.decocereus.com"
        )
        XCTAssertNil(ContextGrabber.normalizeAddressBarURL("search query with spaces"))
        XCTAssertNil(ContextGrabber.normalizeAddressBarURL("chrome://newtab"))
        XCTAssertNil(ContextGrabber.normalizeAddressBarURL("dew://agents/live"))
        XCTAssertNil(ContextGrabber.normalizeAddressBarURL("about:blank"))
        XCTAssertNil(ContextGrabber.normalizeAddressBarURL("file:///tmp/test.html"))

        let window = CGRect(x: 0, y: 0, width: 1400, height: 900)
        XCTAssertNil(ContextGrabber.visibleAreaScore(elementFrame: CGRect(x: 0, y: 0, width: 0, height: 0), windowFrame: window))
        XCTAssertNil(ContextGrabber.visibleAreaScore(elementFrame: CGRect(x: 0, y: 0, width: 40, height: 40), windowFrame: window))
        XCTAssertNil(ContextGrabber.visibleAreaScore(elementFrame: CGRect(x: -2000, y: 0, width: 1200, height: 800), windowFrame: window))
        let sidebarScore =
            ContextGrabber.visibleAreaScore(elementFrame: CGRect(x: 0, y: 50, width: 300, height: 800), windowFrame: window) ?? 0
        let mainScore =
            ContextGrabber.visibleAreaScore(elementFrame: CGRect(x: 300, y: 50, width: 1100, height: 850), windowFrame: window) ?? 0
        XCTAssertGreaterThan(mainScore, sidebarScore)

        let empty = ContextGrabber.capture(targetApp: nil)
        XCTAssertNil(empty.url)
        XCTAssertNil(empty.clipboardImagePNG)
        XCTAssertEqual(empty.text, "")
    }
}
