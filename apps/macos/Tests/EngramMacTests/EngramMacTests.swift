import XCTest
@testable import EngramMac

final class EngramMacTests: XCTestCase {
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
        XCTAssertEqual(blocks[1], .table([
            ["Col A", "Col B"],
            ["foo", "B|C"],
            ["tail", "D|"],
        ]))
        XCTAssertEqual(blocks[2], .code(language: "makefile", text: "build:\n\tcargo test"))
    }

    func testAnswerInlineLinksCitationsOutsideCodeAndPreservesHeadingFamily() {
        let attr = AnswerInline.attributed("See [2] and `[3]`", size: 17.5, weight: 500, family: .bricolage)
        let links = attr.runs.compactMap { $0.link?.absoluteString }
        XCTAssertEqual(links, ["engram-cite://2"])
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
            .appendingPathComponent("engram-diag-test-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        Diagnostics.log("unit_test_event", level: "info", fields: ["k": "v"], in: dir)
        Diagnostics.flushForTests()

        let appLog = dir.appendingPathComponent("app.jsonl")
        let content = try String(contentsOf: appLog, encoding: .utf8)
        XCTAssertTrue(content.contains("\"event\":\"unit_test_event\""), content)
        XCTAssertTrue(content.contains("\"k\":\"v\""), content)

        // Rotation triggers when size >= limit.
        Diagnostics.rotateIfOversized(appLog, limit: 1)
        XCTAssertTrue(FileManager.default.fileExists(atPath: appLog.appendingPathExtension("1").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: appLog.path))

        // Daemon log sink rotates mid-stream as chunks arrive.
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
          "path": "/Users/test/Engram/profile.md",
          "updated_at": "2026-12-08T12:00:00Z",
          "content": "# About Me\\n\\n## Focus & Projects\\n- Engram\\n",
          "char_count": 43,
          "word_count": 7,
          "interview_prompt_version": "v1",
          "interview_prompt": "Call brain_profile_get first.",
          "harness_snippet": "Use brain_profile_get.",
          "template": "# About Me\\n"
        }
        """.data(using: .utf8)!
        let profile = try JSONDecoder().decode(ProfileResponse.self, from: json)
        XCTAssertTrue(profile.exists)
        XCTAssertEqual(profile.wordCount, 7)
        XCTAssertEqual(profile.interviewPromptVersion, "v1")
        XCTAssertTrue(profile.harnessSnippet.contains("brain_profile_get"))
    }
}
