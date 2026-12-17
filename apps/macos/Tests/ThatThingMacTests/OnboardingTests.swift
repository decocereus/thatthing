import AppKit
import SwiftUI
import XCTest

@testable import ThatThingMac

@MainActor
final class OnboardingTests: XCTestCase {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    private let client = DaemonClient(baseURLString: "http://127.0.0.1:9")

    func testDecodesAgentRulesAndHook() throws {
        let rules = try decode(
            RulesStatus.self,
            """
            {"text":"## That Thing (my personal library)\\n- one\\n- two","start_marker":"<!-- thatthing:rules:start -->",
             "end_marker":"<!-- thatthing:rules:end -->","targets":[
              {"harness":"claude-code","display_name":"Claude Code","detected":true,"file":"/tmp/h/.claude/CLAUDE.md","installed":true},
              {"harness":"cursor","display_name":"Cursor","detected":true,"installed":false,"paste_into":"Cursor Settings > Rules > User Rules"},
              {"harness":"windsurf","detected":false,"installed":false,"error":"permission denied"}]}
            """)
        XCTAssertEqual(rules.ruleLineCount, 2)
        XCTAssertEqual(rules.targets.map(\.harness), ["claude-code", "cursor", "windsurf"])
        XCTAssertEqual(rules.targets[0].file, "/tmp/h/.claude/CLAUDE.md")
        XCTAssertNil(rules.targets[1].file)
        XCTAssertEqual(rules.targets[1].pasteInto, "Cursor Settings > Rules > User Rules")
        XCTAssertEqual(rules.targets[2].error, "permission denied")
        XCTAssertEqual(rules.targets[2].displayName, "")

        let hook = try decode(
            HookStatus.self,
            #"{"installed":true,"settings_file":"/tmp/h/.claude/settings.json","command":"'thing' context --hook session-start"}"#)
        XCTAssertTrue(hook.installed)
        XCTAssertEqual(hook.settingsFile, "/tmp/h/.claude/settings.json")
        XCTAssertNil(hook.error)
        XCTAssertFalse(try decode(HookStatus.self, "{}").installed)
    }

    func testDecodesProfileSourcesAndDraft() throws {
        let sources = try decode(
            ProfileSourcesResponse.self,
            #"{"sources":[{"id":"claude-md","label":"~/.claude/CLAUDE.md","detail":"31 lines","count":31,"available":true},{"id":"vault-about-me","label":"Notes","detail":"","count":0,"available":false}]}"#
        )
        XCTAssertEqual(sources.sources.map(\.id), ["claude-md", "vault-about-me"])
        XCTAssertEqual(sources.sources[0].count, 31)
        XCTAssertFalse(sources.sources[1].available)

        let draft = try decode(
            ProfileDraftResponse.self,
            """
            {"drafted_by":"local","drafted_by_name":"That Thing (on this Mac)","content":"# About Me\\n",
             "fallback_reason":"No agent signed in","sections":[{"name":"About Me","lines":[{"text":"Sam","source":"CLAUDE.md"}]}]}
            """)
        XCTAssertEqual(draft.draftedByName, "That Thing (on this Mac)")
        XCTAssertEqual(draft.sections.first?.lines.first?.source, "CLAUDE.md")
        XCTAssertEqual(draft.fallbackReason, "No agent signed in")
        XCTAssertEqual(try decode(ProfileDraftResponse.self, "{}").draftedBy, "local")
    }

    func testDecodesProjectsAndImports() throws {
        let suggestions = try decode(
            ProjectSuggestionsResponse.self, #"{"projects":[{"name":"Tidepool","goal":"Ship v1","source":"profile"}]}"#)
        XCTAssertEqual(suggestions.projects.first?.goal, "Ship v1")

        let created = try decode(
            CreateProjectsResponse.self,
            #"{"created":[{"name":"Tidepool","slug":"tidepool","space":"tidepool","plan_key":"project/tidepool/plan","plan_capture_id":"01P","space_created":true}]}"#
        )
        XCTAssertEqual(created.created.first?.planKey, "project/tidepool/plan")
        XCTAssertEqual(created.created.first?.planCaptureID, "01P")
        XCTAssertTrue(created.created.first?.spaceCreated == true)

        let sources = try decode(
            ImportSourcesResponse.self,
            #"{"max_batch":500,"sources":[{"id":"safari","label":"Safari","available":false,"count":0,"detail":"Needs Full Disk Access","needs_access":"full_disk_access"}]}"#
        )
        XCTAssertEqual(sources.maxBatch, 500)
        XCTAssertEqual(sources.sources.first?.needsAccess, "full_disk_access")

        let reading = try decode(ImportJob.self, #"{"id":"j1","state":"reading","done":3,"total":40}"#)
        XCTAssertEqual(reading.state, .reading)
        XCTAssertFalse(reading.finished)
        XCTAssertNil(reading.result)

        let done = try decode(
            ImportJob.self,
            """
            {"id":"j1","state":"done","done":40,"total":40,"result":{"imported":38,"skipped_duplicates":2,"found":40,"capped":true,
             "groups":[{"id":"g1","label":"SwiftUI","terms":["swiftui"],"count":12,"examples":["A"],"capture_ids":["c1","c2"],
             "suggestions":["Study later"],"suggested_space":"reading"}],"ungrouped_ids":["c9"],"grouped_by":"keywords","enrichment_queued":38}}
            """)
        XCTAssertTrue(done.finished)
        XCTAssertEqual(done.result?.groups.first?.captureIDs, ["c1", "c2"])
        XCTAssertEqual(done.result?.ungroupedIDs, ["c9"])
        XCTAssertTrue(done.result?.capped == true)
        XCTAssertEqual(try decode(ImportJob.self, #"{"id":"j","state":"failed","error":"boom"}"#).state, .failed)
        XCTAssertEqual(try decode(ImportJob.self, #"{"id":"j","state":"something-new"}"#).state, .reading)
        XCTAssertEqual(try decode(ApplyImportGroupsResponse.self, #"{"updated":12}"#).updated, 12)

        let body = try XCTUnwrap(
            String(
                data: DaemonClient.encoder.encode(ImportGroupChoice(captureIds: ["c1"], intent: "Study later", space: "reading")),
                encoding: .utf8))
        XCTAssertTrue(body.contains(#""capture_ids":["c1"]"#))
    }

    func testDecodesAgentActivity() throws {
        let activity = try decode(
            AgentActivityResponse.self,
            """
            {"items":[{"ts":"2026-12-17T10:00:02Z","tool":"brain_recall","profile":"claude-code","client":"Claude Code",
              "query":"Tidepool","project":"tidepool","allowed":true,"captures":[{"id":"c1","title":"Springs","intent":"Polish","space":"tidepool"}]},
             {"ts":"2026-12-17T10:00:01Z","tool":"brain_profile_get","profile":"codex","client":"Codex","allowed":true,"captures":[]}]}
            """)
        XCTAssertEqual(activity.items.count, 2)
        XCTAssertTrue(activity.items[0].isRecall)
        XCTAssertEqual(activity.items[0].captures.first?.intent, "Polish")
        XCTAssertTrue(activity.items[1].isProfileRead)
        XCTAssertNil(activity.items[1].query)
    }

    func testProfileMarkdownFromKeptLines() throws {
        let model = ProfileDraftModel(client: client, live: false)
        model.show(
            try decode(
                ProfileDraftResponse.self,
                """
                {"drafted_by":"claude","drafted_by_name":"Claude Code","sections":[
                 {"name":"About Me","lines":[{"text":"Sam, iOS developer.","source":"memory"}]},
                 {"name":"Focus & Projects","lines":[{"text":"Tidepool v1.","source":"CLAUDE.md"},{"text":"Northwind.","source":"AGENTS.md"}]},
                 {"name":"Tools & Taste","lines":[{"text":"SwiftUI.","source":"CLAUDE.md"}]},
                 {"name":"Communication","lines":[]}]}
                """))
        XCTAssertEqual(model.totalLines, 4)
        model.toggle(.init(section: 1, line: 1))
        model.toggle(.init(section: 2, line: 0))
        XCTAssertEqual(model.keptLines, 2)
        XCTAssertEqual(model.markdown, "# About Me\n- Sam, iOS developer.\n\n## Focus & Projects\n- Tidepool v1.\n")
        model.toggle(.init(section: 2, line: 0))
        XCTAssertTrue(model.markdown.hasSuffix("## Tools & Taste\n- SwiftUI.\n"))

        model.beginTextEdit()
        model.text = "# About Me\n- Edited\n"
        XCTAssertEqual(model.markdown, "# About Me\n- Edited\n")

        XCTAssertEqual(OnboardingText.composeProfile([]), "# About Me\n")
        let profile = ProfileStepModel(client: client, live: false)
        profile.answers = ["Building apps\n\nwriting", "", "Swift", "", "Never push to main"]
        XCTAssertEqual(
            profile.freshMarkdown,
            "# About Me\n- Building apps\n- writing\n\n## Tools & Taste\n- Swift\n\n## Working Constraints\n- Never push to main\n")
    }

    func testKickoffPromptAndSlugs() {
        XCTAssertEqual(
            OnboardingText.kickoffPrompt(project: "Tidepool", slug: "tidepool"),
            "I'm starting work on Tidepool. Use That Thing to pull everything I've saved about it. "
                + "List what's useful and what's missing, then draft project/tidepool/plan for me to approve.")
        XCTAssertEqual(OnboardingText.slug("YouTube channel"), "youtube-channel")
        XCTAssertEqual(OnboardingText.slug("  Tidepool!! v2 "), "tidepool-v2")
        XCTAssertEqual(OnboardingText.slug("Café menu"), "caf-menu")
        XCTAssertEqual(OnboardingText.slug("!!!"), "")
        XCTAssertEqual(OnboardingText.slug(String(repeating: "ab ", count: 40)).count, 59)
        XCTAssertEqual(OnboardingText.planKey("tidepool"), "project/tidepool/plan")

        let projects = ProjectsStepModel(client: client, live: false)
        projects.rows = [
            ProjectDraft(name: "Tidepool", goal: ""), ProjectDraft(on: false, name: "Off", goal: ""), ProjectDraft(name: " ", goal: ""),
        ]
        XCTAssertEqual(projects.chosen.map(\.slug), ["tidepool"])
        XCTAssertEqual(projects.summary.keys, "project/tidepool/plan")
        projects.newName = "YouTube channel"
        projects.add()
        XCTAssertEqual(projects.rows.map(\.name), ["Tidepool", "Off", "YouTube channel"])
    }

    func testTryItFindsARecallAndTimesOut() throws {
        var now = Date(timeIntervalSince1970: 1_000_000)
        let model = TryItModel(client: client, live: false, now: { now })
        XCTAssertEqual(model.phase, .idle)
        model.checkTimeout()
        XCTAssertEqual(model.phase, .idle)

        model.startWaiting(agent: "Claude Code")
        XCTAssertEqual(model.phase, .waiting)
        let profileOnly = try decode(
            [AgentActivityItem].self,
            #"[{"ts":"2026-12-17T10:00:01Z","tool":"brain_profile_get","profile":"claude-code","client":"Claude Code","allowed":true,"captures":[]}]"#
        )
        model.ingest(profileOnly)
        XCTAssertEqual(model.phase, .waiting)
        XCTAssertTrue(model.readProfile)

        now += TryItModel.timeout - 1
        model.checkTimeout()
        XCTAssertEqual(model.phase, .waiting)
        now += 1
        model.checkTimeout()
        XCTAssertEqual(model.phase, .failed)

        model.tryAgain()
        XCTAssertEqual(model.phase, .waiting)
        XCTAssertEqual(model.since, now)
        XCTAssertTrue(model.calls.isEmpty)

        let recall = try decode(
            [AgentActivityItem].self,
            """
            [{"ts":"2026-12-17T10:05:00Z","tool":"brain_recall","profile":"claude-code","client":"Claude Code","allowed":true,
              "captures":[{"id":"c1","title":"A"},{"id":"c2","title":"B"}]},
             {"ts":"2026-12-17T10:05:01Z","tool":"brain_search","profile":"claude-code","client":"Claude Code","allowed":true,
              "captures":[{"id":"c2","title":"B"},{"id":"c3","title":"C"}]},
             {"ts":"2026-12-17T10:05:02Z","tool":"brain_recall","profile":"x","client":"X","allowed":false,"captures":[{"id":"c9","title":"Z"}]}]
            """)
        model.ingest(recall)
        model.ingest(recall)
        XCTAssertEqual(model.phase, .found)
        XCTAssertEqual(model.usedCaptures.map(\.id), ["c1", "c2", "c3"])
        XCTAssertEqual(model.callerName, "Claude Code")
        now += TryItModel.timeout * 2
        model.checkTimeout()
        XCTAssertEqual(model.phase, .found)

        model.reset()
        XCTAssertEqual(model.phase, .idle)
        XCTAssertTrue(model.usedCaptures.isEmpty)
    }

    func testAgentRowsMergeScanAndRulesTargets() throws {
        let agents = AgentsStepModel(client: client, live: false)
        agents.scanOverride = try decode(
            [HarnessReport].self,
            """
            [{"id":"codex","display_name":"Codex","detected":true,"connected":true},
             {"id":"claude-code","display_name":"Claude Code","detected":true,"connected":false},
             {"id":"windsurf","display_name":"Windsurf","detected":false}]
            """)
        agents.rules = try decode(
            RulesStatus.self,
            """
            {"text":"x","targets":[{"harness":"codex","display_name":"Codex","detected":true,"file":"/tmp/h/.codex/AGENTS.md","installed":true},
             {"harness":"cursor","display_name":"Cursor","detected":true,"installed":false,"paste_into":"Cursor Settings"}]}
            """)
        XCTAssertEqual(agents.rows.map(\.slug), ["claude-code", "cursor", "codex"])
        XCTAssertEqual(agents.unconnected.count, 2)
        XCTAssertEqual(agents.primaryTitle, "Connect 2 more and add rules")
        XCTAssertTrue(agents.detail(for: agents.rows[2]).text.hasPrefix("Connected · rules added to"))
        XCTAssertEqual(agents.detail(for: agents.rows[0]).text, "On this Mac, not connected")
        agents.rulesOn = false
        XCTAssertEqual(agents.primaryTitle, "Connect 2 more")
    }

    func testWeeklyReviewNeverTouchesNotificationsOutsideAnAppBundle() {
        XCTAssertFalse(WeeklyReview.canUseNotifications)
        XCTAssertEqual(WeeklyReview.trigger.weekday, 1)
        XCTAssertEqual(WeeklyReview.trigger.hour, 10)
    }

    func testWelcomeBeginButtonReceivesClicksAndAdvancesOnboarding() throws {
        _ = NSApplication.shared
        let app = AppModel(client: client)
        let model = OnboardingModel(client: client, live: false)
        let size = OnboardingView.windowSize
        let window = MainWindow(
            contentRect: NSRect(origin: NSPoint(x: -20000, y: -20000), size: size),
            styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered, defer: false
        )
        window.alphaValue = 0
        window.isReleasedWhenClosed = false
        window.isMovableByWindowBackground = true
        let hosting = NSHostingView(rootView: OnboardingView(app: app, client: client, model: model, finish: {}))
        hosting.sizingOptions = []
        hosting.safeAreaRegions = []
        hosting.translatesAutoresizingMaskIntoConstraints = false
        let container = NSView(frame: NSRect(origin: .zero, size: size))
        container.addSubview(hosting)
        NSLayoutConstraint.activate([
            hosting.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            hosting.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            hosting.topAnchor.constraint(equalTo: container.topAnchor),
            hosting.bottomAnchor.constraint(equalTo: container.bottomAnchor),
        ])
        window.contentView = container
        window.setContentSize(size)
        window.orderBack(nil)
        defer { window.orderOut(nil) }
        window.layoutIfNeeded()
        hosting.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1))

        let rep = try XCTUnwrap(hosting.bitmapImageRepForCachingDisplay(in: hosting.bounds))
        hosting.cacheDisplay(in: hosting.bounds, to: rep)
        var minX = Int.max
        var maxX = Int.min
        var minY = Int.max
        var maxY = Int.min
        let scaleX = CGFloat(rep.pixelsWide) / hosting.bounds.width
        let scaleY = CGFloat(rep.pixelsHigh) / hosting.bounds.height
        for py in 0..<rep.pixelsHigh {
            for px in 0..<Int(480 * scaleX) {
                guard let color = rep.colorAt(x: px, y: py)?.usingColorSpace(.deviceRGB) else { continue }
                if color.blueComponent > 0.7, color.redComponent < 0.65, color.greenComponent > 0.45 {
                    minX = min(minX, px)
                    maxX = max(maxX, px)
                    minY = min(minY, py)
                    maxY = max(maxY, py)
                }
            }
        }
        XCTAssertLessThan(minX, maxX, "Expected rendered Begin button pill in left pane")
        let clickPoint = NSPoint(
            x: CGFloat(minX + maxX) / 2.0 / scaleX,
            y: hosting.bounds.height - CGFloat(minY + maxY) / 2.0 / scaleY
        )

        let down = try XCTUnwrap(
            NSEvent.mouseEvent(
                with: .leftMouseDown, location: clickPoint, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
        let up = try XCTUnwrap(
            NSEvent.mouseEvent(
                with: .leftMouseUp, location: clickPoint, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime + 0.01,
                windowNumber: window.windowNumber, context: nil, eventNumber: 2, clickCount: 1, pressure: 0))
        window.sendEvent(down)
        window.sendEvent(up)
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1))

        XCTAssertEqual(app.onboardingStep, 1, "Clicking Begin should advance from WelcomeStep (0) to VaultStep (1)")
    }
}
