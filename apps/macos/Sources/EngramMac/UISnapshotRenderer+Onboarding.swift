import AppKit
import SwiftUI

/// Every onboarding step and substate, light and dark, from prefilled models. No network:
/// `OnboardingModel(live: false)` never calls the daemon or starts a timer.
extension UISnapshotRenderer {
    static func renderOnboarding(to dir: URL, client: DaemonClient, app: AppModel) throws {
        var states: [(name: String, step: Int, model: OnboardingModel)] = []
        func add(_ name: String, step: Int, _ configure: (OnboardingModel) throws -> Void) throws {
            let model = OnboardingModel(client: client, live: false)
            try configure(model)
            states.append((name, step, model))
        }

        try add("0-welcome", step: 0) { _ in }
        try add("1-brain", step: 1) { _ in }
        try add("2-agents", step: 2) { try fillAgents($0.agents, applied: false) }
        try add("2-agents-lines", step: 2) { model in
            try fillAgents(model.agents, applied: false)
            model.agents.showLines = true
            let kept = ["claude-code", "codex"]
            model.agents.scanOverride = model.agents.scanOverride?.filter { kept.contains($0.slug) }
            model.agents.rules?.targets.removeAll { !kept.contains($0.harness) }
        }
        try add("2-agents-applied", step: 2) { try fillAgents($0.agents, applied: true) }
        try add("3-about-you-sources", step: 3) { try fillProfileSources($0.profile) }
        try add("3-about-you-reading", step: 3) { model in
            try fillProfileSources(model.profile)
            model.profile.draft.phase = .reading(sources: 3)
        }
        try add("3-about-you-draft", step: 3) { model in
            try fillProfileSources(model.profile)
            model.profile.profilePath = "/Users/sam/Engram/profile.md"
            model.profile.draft.show(try decode(draftJSON))
            model.profile.draft.toggle(.init(section: 1, line: 2))
        }
        try add("3-about-you-fresh", step: 3) { model in
            model.profile.mode = .fresh
            model.profile.question = 1
            model.profile.answers[1] = "Tidepool, an iOS habit tracker. Done means v1 in the App Store by March 15."
        }
        try add("4-projects", step: 4) { fillProjects($0.projects) }
        try add("5-saves-pick", step: 5) { try fillImportSources($0.saves) }
        try add("5-saves-importing", step: 5) { model in
            try fillImportSources(model.saves)
            model.saves.phase = .importing
            model.saves.job = try decode(#"{"id":"job","state":"saving","done":143,"total":260}"#)
        }
        try add("5-saves-groups", step: 5) { model in
            model.projects.created = try decode(createdJSON)
            model.saves.show(try decode(importJobJSON))
            model.saves.choices["g1"]?.intent = "Polish for Tidepool's onboarding"
        }
        for phase in [TryItModel.Phase.idle, .waiting, .found, .failed] {
            try add("6-try-\(phase)", step: 6) { model in
                model.projects.created = try decode(createdJSON)
                model.tryIt.target = .claudeCode
                if phase != .idle { model.tryIt.startWaiting(agent: "Claude Code") }
                if phase == .found {
                    model.tryIt.ingest(try decode([AgentActivityItem].self, activityJSON))
                    model.tryIt.sunTinted = true
                }
                if phase == .failed { model.tryIt.phase = .failed }
            }
        }
        try add("7-done", step: 7) { _ in }

        for state in states {
            for (appearance, suffix) in [(NSAppearance.Name.aqua, "light"), (.darkAqua, "dark")] {
                app.onboardingStep = state.step
                try writeSnapshot(
                    OnboardingView(app: app, client: client, model: state.model, finish: {}),
                    size: OnboardingView.windowSize,
                    appearance: appearance,
                    backdrop: NSColor(Palette.ground),
                    to: dir.appendingPathComponent("onboarding-\(state.name)-\(suffix).png"))
            }
        }

        let profile: ProfileResponse = try decode(
            ##"{"exists":true,"path":"/Users/sam/Engram/profile.md","content":"# About Me\n","interview_prompt":"Interview","export_prompt":"Export","harness_snippet":"Snippet"}"##
        )
        let built: ProfileDraftResponse = try decode(draftJSON)
        for (appearance, suffix) in [(NSAppearance.Name.aqua, "light"), (.darkAqua, "dark")] {
            try writeSnapshot(
                ScrollView { ProfilePane(client: client, preview: profile, previewDraft: built).padding(24) }
                    .frame(width: 544),
                size: NSSize(width: 544, height: 720),
                appearance: appearance,
                backdrop: NSColor(Palette.ground),
                to: dir.appendingPathComponent("settings-profile-build-\(suffix).png"))
        }
    }

    private static func decode<T: Decodable>(_ json: String) throws -> T {
        try JSONDecoder().decode(T.self, from: Data(json.utf8))
    }

    private static func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    private static func fillAgents(_ agents: AgentsStepModel, applied: Bool) throws {
        let pending = applied ? "true" : "false"
        agents.scanOverride = try decode(
            """
            [{"id":"claude-code","display_name":"Claude Code","detected":true,"engram_connected":true},
             {"id":"codex","display_name":"Codex","detected":true,"engram_connected":true},
             {"id":"opencode","display_name":"OpenCode","detected":true,"engram_connected":true},
             {"id":"claude-desktop","display_name":"Claude Desktop","detected":true,"engram_connected":\(pending)},
             {"id":"cursor","display_name":"Cursor","detected":true,"engram_connected":\(pending)},
             {"id":"windsurf","display_name":"Windsurf","detected":false,"engram_connected":false}]
            """)
        let rulesText = """
            ## That Thing (my personal library)
            - When a task touches one of my projects, call brain_recall first with a one-line task description and the project name. Say which saves you used.
            - Before answering questions about me, my preferences or my plans, call brain_profile_get.
            - When I say "remember" or "save", or share a link with a reason, call brain_capture with my reason as the intent. Ask for the reason if I gave none.
            - When a task ends in a decision, a fix for a repeated problem, or a changed plan, propose one capture. Save it only after I say yes.
            - Update ongoing notes by their key (project/<slug>/plan) instead of adding copies.
            - Never save secrets, credentials or other people's private data.
            """
        let home = NSHomeDirectory()
        let installed = applied ? "true" : "false"
        let json = """
            {"text":\(String(data: try JSONEncoder().encode(rulesText), encoding: .utf8) ?? "\"\""),
             "start_marker":"<!-- thatthing:rules:start -->","end_marker":"<!-- thatthing:rules:end -->",
             "targets":[
              {"harness":"claude-code","display_name":"Claude Code","detected":true,"file":"\(home)/.claude/CLAUDE.md","installed":\(installed)},
              {"harness":"codex","display_name":"Codex","detected":true,"file":"\(home)/.codex/AGENTS.md","installed":\(installed)},
              {"harness":"opencode","display_name":"OpenCode","detected":true,"file":"\(home)/.config/opencode/AGENTS.md","installed":\(installed)},
              {"harness":"claude-desktop","display_name":"Claude Desktop","detected":true,"installed":false,"paste_into":"Settings > Profile > personal preferences"},
              {"harness":"cursor","display_name":"Cursor","detected":true,"installed":false,"paste_into":"Cursor Settings > Rules > User Rules"}
             ]}
            """
        agents.rules = try decode(json)
        agents.applied = applied
    }

    private static func fillProfileSources(_ profile: ProfileStepModel) throws {
        profile.sources =
            try decode(
                ProfileSourcesResponse.self,
                """
                {"sources":[
                 {"id":"claude-memory","label":"Claude Code memory","detail":"14 notes in ~/.claude/projects","count":14,"available":true},
                 {"id":"claude-md","label":"~/.claude/CLAUDE.md","detail":"31 lines","count":31,"available":true},
                 {"id":"codex-agents","label":"~/.codex/AGENTS.md","detail":"12 lines","count":12,"available":true},
                 {"id":"vault-about-me","label":"About-me notes in your library","detail":"None yet","count":0,"available":false}
                ]}
                """
            ).sources
        profile.chosen = ["claude-memory", "claude-md", "codex-agents"]
        profile.loaded = true
    }

    private static func fillProjects(_ projects: ProjectsStepModel) {
        projects.rows = [
            ProjectDraft(name: "Tidepool", goal: "Ship v1 to the App Store by March 15"),
            ProjectDraft(name: "YouTube channel", goal: "One build video every Friday"),
            ProjectDraft(on: false, name: "Northwind", goal: "Deliver the driver app beta"),
        ]
        projects.suggested = true
        projects.loaded = true
    }

    private static func fillImportSources(_ saves: SavesStepModel) throws {
        let response = try decode(
            ImportSourcesResponse.self,
            """
            {"max_batch":500,"sources":[
             {"id":"chrome","label":"Chrome bookmarks","available":true,"count":212,"detail":"212 bookmarks"},
             {"id":"arc","label":"Arc","available":true,"count":48,"detail":"48 bookmarks"},
             {"id":"safari","label":"Safari bookmarks","available":false,"count":0,"detail":"Needs Full Disk Access","needs_access":"full_disk_access"},
             {"id":"brave","label":"Brave","available":false,"count":0,"detail":"Not on this Mac"},
             {"id":"edge","label":"Edge","available":false,"count":0,"detail":"Not on this Mac"},
             {"id":"markdown","label":"Markdown or Obsidian","available":true,"count":0,"detail":"Choose a folder"}
            ]}
            """)
        saves.sources = response.sources
        saves.maxBatch = response.maxBatch
        saves.chosen = ["chrome", "arc"]
        saves.loaded = true
    }

    private static let draftJSON = """
        {"drafted_by":"claude","drafted_by_name":"Claude Code","content":"","sections":[
         {"name":"About Me","lines":[{"text":"Sam Okafor, indie iOS developer in Lagos. Posts build videos on YouTube.","source":"Claude Code memory"}]},
         {"name":"Focus & Projects","lines":[
           {"text":"Tidepool: an iOS habit tracker, v1 due March 15.","source":"CLAUDE.md"},
           {"text":"A YouTube build video every Friday.","source":"Claude Code memory"},
           {"text":"Northwind: contract work on a logistics app, 3 days a week.","source":"AGENTS.md"}]},
         {"name":"Tools & Taste","lines":[{"text":"SwiftUI and TCA, Xcode Cloud. Likes quiet, dense interfaces.","source":"CLAUDE.md"}]},
         {"name":"Communication","lines":[{"text":"Short answers. Push back when I'm wrong.","source":"CLAUDE.md"}]},
         {"name":"Working Constraints","lines":[{"text":"Never commit to main. Ask before installing packages.","source":"AGENTS.md"}]}
        ]}
        """

    private static let createdJSON = """
        [{"name":"Tidepool","slug":"tidepool","space":"tidepool","plan_key":"project/tidepool/plan","plan_capture_id":"01PLAN1","space_created":true},
         {"name":"YouTube channel","slug":"youtube-channel","space":"youtube-channel","plan_key":"project/youtube-channel/plan","plan_capture_id":"01PLAN2","space_created":true}]
        """

    private static let importJobJSON = """
        {"id":"job","state":"done","done":260,"total":260,"result":{"imported":260,"skipped_duplicates":0,"found":260,"capped":false,
         "grouped_by":"embeddings","enrichment_queued":260,"ungrouped_ids":["a","b","c","d","e","f","g"],"groups":[
          {"id":"g1","label":"SwiftUI animation","terms":["swiftui","animation"],"count":41,"capture_ids":["1"],
           "examples":["Spring animations in SwiftUI","matchedGeometryEffect, explained","Haptics that feel right"],
           "suggestions":["Polish for Tidepool's onboarding","Ideas for a video","Just interesting"],"suggested_space":"tidepool"},
          {"id":"g2","label":"YouTube thumbnails and hooks","terms":["youtube"],"count":27,"capture_ids":["2"],
           "examples":["The first 5 seconds","Thumbnails that got 10% CTR","Why your intro loses people"],
           "suggestions":["Make Friday videos land","Study later","Just interesting"],"suggested_space":"youtube-channel"},
          {"id":"g3","label":"pricing indie apps","terms":["pricing"],"count":19,"capture_ids":["3"],
           "examples":["How I priced my first app","Paywall A/B results","Lifetime vs subscription"],
           "suggestions":["Pricing for Tidepool v1","Study later","Just interesting"],"suggested_space":"reading"}
         ]}}
        """

    private static let activityJSON = """
        [{"ts":"2026-12-17T10:00:02Z","tool":"brain_recall","profile":"claude-code","client":"Claude Code","query":"Tidepool kickoff","project":"tidepool","allowed":true,
          "captures":[
           {"id":"c1","title":"Spring animations in SwiftUI","intent":"Polish for Tidepool's onboarding","space":"tidepool"},
           {"id":"c2","title":"How I priced my first indie app","intent":"Pricing for Tidepool v1","space":"tidepool"},
           {"id":"c3","title":"Tidepool plan","intent":"Ship v1 to the App Store by March 15","space":"tidepool"},
           {"id":"c4","title":"Onboarding teardown: Streaks","intent":"","space":"reading"}]},
         {"ts":"2026-12-17T10:00:01Z","tool":"brain_profile_get","profile":"claude-code","client":"Claude Code","allowed":true,"captures":[]}]
        """
}
