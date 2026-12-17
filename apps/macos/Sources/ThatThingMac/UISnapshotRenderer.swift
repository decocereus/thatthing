import AppKit
import SwiftUI

@MainActor
enum UISnapshotRenderer {
    static func renderAll(to directoryPath: String) throws {
        let dir = URL(fileURLWithPath: directoryPath, isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        Typeface.registerBundledFonts()

        let client = DaemonClient(baseURLString: "http://127.0.0.1:9")
        let app = AppModel(client: client)

        try writeSnapshot(
            OnboardingView(app: app, client: client, finish: {}),
            size: OnboardingView.windowSize,
            appearance: .aqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("welcome-light.png")
        )
        try renderOnboarding(to: dir, client: client, app: app)
        app.onboardingStep = 0

        let context = GrabbedContext(
            url: "https://x.com/example/status/123", title: "How to build an AI agency",
            text: "", sourceApp: "Browser",
            selectedText:
                "I've spent almost 5 years implementing AI and automation for just under 100 companies, and this continues to be the biggest opportunity right now. Companies are now fully bought in, and massive AI budgets are already set for 2027."
        )
        let recall = RecallModel(client: client, context: context)
        recall.savedPage = try JSONDecoder().decode(
            SearchHit.self,
            from: Data(
                #"{"id":"page","title":"How to Build a $20K/mo AI Agency in 2027","intent":"Look at the pricing examples before writing the proposal.","space":"agency","captured_at":"2026-12-04T08:00:00Z","type":"article"}"#
                    .utf8))
        recall.related = try JSONDecoder().decode(
            [SearchHit].self,
            from: Data(
                #"[{"id":"video","title":"From 0 to $20K/Mo Selling AI Operating Systems","type":"video","space":"agency"}]"#.utf8))
        for (mode, name, appearance) in [
            (RecallView.Mode.results, "recall-dark", NSAppearance.Name.darkAqua),
            (.ask, "recall-ask-light", .aqua), (.save, "recall-save-dark", .darkAqua),
        ] {
            try writeSnapshot(
                RecallView(app: app, model: recall, agent: recall.agent, close: {}, focus: {}, mode: mode).padding(20),
                size: NSSize(width: 512, height: mode == .results ? 386 : 334),
                appearance: appearance, backdrop: NSColor(hex: appearance == .aqua ? 0xE0E1E5 : 0x141518),
                to: dir.appendingPathComponent(name + ".png"))
        }
        let saves = """
            [
                {"id":"itinerary","type":"note","captured_at":"2026-05-17T10:00:00Z","title":"Kyoto itinerary","space":"travel","link_count":2},
                {"type":"article","captured_at":"2026-05-16T10:00:00Z","title":"The science of memory","space":"reading","link_count":3},
                {"type":"image","captured_at":"2026-05-15T10:00:00Z","title":"Book cover studies","space":"design"},
                {"type":"video","captured_at":"2026-05-14T10:00:00Z","title":"How to shoot on film","space":"film","snippet":"Use the light meter before you load the film.","source_anchor":{"line":12,"end_line":12,"seconds":162,"url":"https://www.youtube.com/watch?v=example&t=162"}},
                {"type":"note","captured_at":"2026-05-13T10:00:00Z","title":"Ideas for the short film","space":"film"},
                {"type":"link","captured_at":"2026-05-12T10:00:00Z","title":"A guide to Tokyo’s small galleries","space":"travel"}
            ]
            """
        app.ask.recent = try JSONDecoder().decode([SearchHit].self, from: Data(saves.utf8))
        for dark in [false, true] {
            try writeSnapshot(
                MainShell(app: app, client: client),
                size: dark ? NSSize(width: 760, height: 520) : NSSize(width: 980, height: 620),
                appearance: dark ? .darkAqua : .aqua,
                backdrop: NSColor(Palette.ground),
                to: dir.appendingPathComponent(dark ? "ask-dark.png" : "ask-light.png")
            )
        }

        app.ask.matches = app.ask.recent.filter { $0.space == "film" }
        app.ask.text = "film"
        try writeSnapshot(
            MainShell(app: app, client: client, sidebarVisible: false),
            size: NSSize(width: 820, height: 560),
            appearance: .aqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("search-light.png")
        )
        app.ask.text = ""
        app.ask.matches = []
        app.ask.phase = .answer
        app.ask.question = "What did I save about Kyoto?"
        app.ask.answer = "## Kyoto itinerary\nTake the first train to Arashiyama, then walk up to the temples before the crowds arrive. [1]"
        app.ask.sources = Array(app.ask.recent.prefix(1))
        app.ask.activeHarness = "codex"
        try writeSnapshot(
            MainShell(app: app, client: client),
            size: NSSize(width: 960, height: 660),
            appearance: .aqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("answer-light.png")
        )
        app.ask.backHome()
        app.tab = .library
        let detail = try JSONDecoder().decode(
            CaptureItemResponse.self,
            from: Data(
                #"{"frontmatter":{"id":"itinerary","type":"note","space":"travel","captured_at":"2026-05-17T10:00:00Z","title":"Kyoto itinerary","intent":"Take the first train to Arashiyama. Walk up to the temples before the crowds arrive.","fact":{"source":"chat","confidence":"medium","as_of":"2026-05-16"}}}"#
                    .utf8))
        app.selectedCaptureID = detail.frontmatter.id
        for compact in [false, true] {
            try writeSnapshot(
                WorkspaceLayout(app: app, client: client, sidebarVisible: .constant(true)) {
                    LibraryPanes(app: app, items: app.ask.recent, loaded: true) {
                        ItemCard(app: app, client: client, captureID: app.selectedCaptureID, item: detail)
                    }
                },
                size: compact ? NSSize(width: 760, height: 520) : NSSize(width: 1120, height: 680),
                appearance: compact ? .darkAqua : .aqua,
                backdrop: NSColor(Palette.ground),
                to: dir.appendingPathComponent(compact ? "library-dark.png" : "library-light.png")
            )
        }
        app.tab = .ask

        let youtubeModel = CaptureModel(client: client)
        youtubeModel.link = CaptureLinkCard(
            url: "https://www.youtube.com/watch?v=O_zcc6Xl12g",
            initialTitle: "All Code Is Slop (Except Mine) — Lauren Tan",
            preview: decodedPreview(
                #"{"url":"https://www.youtube.com/watch?v=O_zcc6Xl12g","title":"All Code Is Slop (Except Mine) — Lauren Tan","domain":"youtube.com","duration_secs":1642,"capture_type":"video","suggested_space":"building"}"#
            ),
            page: nil,
            loading: false,
            origin: .autoContext
        )
        let shown = CapturePresentation()
        shown.shown = true

        let captureSize = NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 250)
        try writeSnapshot(
            CaptureView(model: youtubeModel, presentation: shown, app: app, choose: { _ in }, notNow: {}),
            size: captureSize,
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x121315),
            to: dir.appendingPathComponent("capture-youtube-dark.png")
        )
        try writeSnapshot(
            CaptureView(model: youtubeModel, presentation: shown, app: app, choose: { _ in }, notNow: {}),
            size: captureSize,
            appearance: .aqua,
            backdrop: NSColor(hex: 0xE7E8EB),
            to: dir.appendingPathComponent("capture-youtube-light.png")
        )

        let loadingModel = CaptureModel(client: client)
        loadingModel.link = CaptureLinkCard(
            url: "https://draw.decocereus.com/",
            initialTitle: "Draw",
            preview: nil,
            page: nil,
            loading: true,
            origin: .autoContext
        )
        try writeSnapshot(
            CaptureView(model: loadingModel, presentation: shown, app: app, choose: { _ in }, notNow: {}),
            size: captureSize,
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x121315),
            to: dir.appendingPathComponent("capture-loading-dark.png")
        )

        let richModel = CaptureModel(client: client)
        richModel.text = "Key takeaway to review with agents"
        let sampleImage = makeSampleThumbnailPNG()
        richModel.image = CaptureImageCard(
            png: sampleImage,
            thumbnail: NSImage(data: sampleImage),
            source: "Screenshot",
            ocrText: "Architecture overview — sync protocol invariants",
            ocrDone: true,
            origin: .user
        )
        richModel.highlight = "Auto-attached context should never stick as a draft when dismissed without edits."
        try writeSnapshot(
            CaptureView(model: richModel, presentation: shown, app: app, choose: { _ in }, notNow: {}),
            size: NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 320),
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x121315),
            to: dir.appendingPathComponent("capture-image-and-quote-dark.png")
        )

        let askModel = CaptureModel(client: client)
        askModel.enterAskView(spaceSlug: "building", captureID: "01SNAPSHOT")
        try writeSnapshot(
            CaptureView(model: askModel, presentation: shown, app: app, choose: { _ in }, notNow: {}),
            size: NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 220),
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x121315),
            to: dir.appendingPathComponent("capture-ask-after-dark.png")
        )

        let demoStatus = try JSONDecoder().decode(DaemonStatus.self, from: Data(#"{"version":"2.0.0"}"#.utf8))
        try writeSnapshot(
            AgentAccessView(status: demoStatus, profiles: ["codex"], preview: true),
            size: NSSize(width: 500, height: 510),
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x1C1D20),
            to: dir.appendingPathComponent("settings-access-dark.png")
        )
        try writeSnapshot(
            RemoteMCPView(
                vault: "/tmp", preview: .init(hostname: "mcp.thatthing.app", configured: true, enabled: true, connected: true),
                previewClients: [
                    RemoteClient(name: RemoteClient.sharedName, lastSeen: "2026-05-16T09:00:00Z", app: nil),
                    RemoteClient(name: "zuko", lastSeen: "2026-05-17T10:00:00Z", app: "Grok"),
                    RemoteClient(name: "iris", lastSeen: nil, app: nil),
                ]
            )
            .padding(24).frame(width: 544),
            size: NSSize(width: 544, height: 360),
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x1C1D20),
            to: dir.appendingPathComponent("settings-remote-mcp-dark.png")
        )
        let demoProfile = try JSONDecoder().decode(
            ProfileResponse.self,
            from: Data(
                ##"""
                {"exists":true,"path":"/tmp/profile.md","content":"# About Me\n\n## Focus & Projects\n- That Thing\n","char_count":44,"word_count":8,
                "interview_prompt":"Interview","export_prompt":"Export","harness_snippet":"Snippet","template":"# About Me\n"}
                """##.utf8)
        )
        try writeSnapshot(
            ProfilePane(client: client, preview: demoProfile).padding(24).frame(width: 544),
            size: NSSize(width: 544, height: 600),
            appearance: .aqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("settings-profile-light.png")
        )
        app.settingsPane = .sync
        try writeSnapshot(
            SettingsView(app: app, client: client),
            size: NSSize(width: 760, height: 520),
            appearance: .aqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("settings-sync-light.png")
        )
        app.settingsPane = .general
        try writeSnapshot(
            SettingsView(app: app, client: client),
            size: NSSize(width: 760, height: 520),
            appearance: .aqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("settings-general-light.png")
        )
        app.settingsPane = .capture
        try writeSnapshot(
            SettingsView(app: app, client: client),
            size: NSSize(width: 760, height: 520),
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x1C1D20),
            to: dir.appendingPathComponent("settings-capture-dark.png")
        )

        if let reuseSettings = decodedSettings(
            #"{"decisions":{"provider":"auto","link_threshold":0.72},"active_decisions_provider":"local","agent_bridge":{},"sync":{"enabled":false,"token_in_keychain":false},"video_transcription":{"enabled":true,"provider":"auto"},"video_transcription_status":{"apple_silicon":true,"detected_models":[{"engine":"cohere-mlx","name":"Cohere Transcribe 2 (8-bit MLX)","path":"/Users/demo/.cache/huggingface/hub/cohere","source":"HuggingFace cache","size_bytes":2410000000,"runtime_ready":true},{"engine":"whisper-cli","name":"Whisper Large v3 Turbo (q5_0)","path":"/Users/demo/models/ggml-large-v3-turbo-q5_0.bin","source":"Dex Editor","size_bytes":547000000,"runtime_ready":true}],"active_engine":"cohere-mlx","ready":true,"cohere_model_present":true,"cohere_runtime_ready":true,"cohere_model_id":"mlx-community/cohere-transcribe-2.0-8bit","cohere_download_size_gb":2.4,"missing_tools":[],"download":{"status":"idle"}}}"#
        ) {
            try writeSnapshot(
                VideoTranscriptionSettingsView(client: client, initialSettings: reuseSettings)
                    .padding(24)
                    .background(Palette.ground),
                size: NSSize(width: 580, height: 190),
                appearance: .darkAqua,
                backdrop: NSColor(hex: 0x1C1D20),
                to: dir.appendingPathComponent("settings-video-reuse-dark.png")
            )
        }

        if let confirmSettings = decodedSettings(
            #"{"decisions":{"provider":"auto","link_threshold":0.72},"active_decisions_provider":"local","agent_bridge":{},"sync":{"enabled":false,"token_in_keychain":false},"video_transcription":{"enabled":false,"provider":"auto"},"video_transcription_status":{"apple_silicon":true,"detected_models":[],"ready":false,"cohere_model_present":false,"cohere_runtime_ready":false,"cohere_model_id":"mlx-community/cohere-transcribe-2.0-8bit","cohere_download_size_gb":2.4,"missing_tools":[],"download":{"status":"idle"}}}"#
        ) {
            try writeSnapshot(
                VideoTranscriptionSettingsView(
                    client: client,
                    initialSettings: confirmSettings,
                    initialConfirmingDownload: true
                )
                .padding(24)
                .background(Palette.ground),
                size: NSSize(width: 580, height: 240),
                appearance: .darkAqua,
                backdrop: NSColor(hex: 0x1C1D20),
                to: dir.appendingPathComponent("settings-video-confirm-dark.png")
            )
            try writeSnapshot(
                VideoTranscriptionSettingsView(
                    client: client,
                    initialSettings: confirmSettings,
                    initialConfirmingDownload: true
                )
                .padding(24)
                .background(Palette.ground),
                size: NSSize(width: 580, height: 240),
                appearance: .aqua,
                backdrop: NSColor(hex: 0xF5F5F7),
                to: dir.appendingPathComponent("settings-video-confirm-light.png")
            )
        }

        try renderPermissionsAndFollowUps(to: dir, app: app, client: client)
    }

    private static func renderPermissionsAndFollowUps(to dir: URL, app: AppModel, client: DaemonClient) throws {
        let permissions = PermissionsPane.Snapshot(
            accessibility: true, screenRecording: false,
            automationDenial: AutomationDenial(appName: "Google Chrome", bundleID: "com.google.Chrome", at: Date()))
        for dark in [false, true] {
            try writeSnapshot(
                VStack(alignment: .leading, spacing: 4) {
                    Text(SettingsPane.permissions.title).textStyle(.title)
                    Text(SettingsPane.permissions.subtitle ?? "").textStyle(.body, Palette.text2).padding(.bottom, 14)
                    PermissionsPane(preview: permissions)
                }
                .padding(28)
                .frame(width: 600, alignment: .topLeading),
                size: NSSize(width: 600, height: 420),
                appearance: dark ? .darkAqua : .aqua,
                backdrop: NSColor(Palette.ground),
                to: dir.appendingPathComponent(dark ? "settings-permissions-dark.png" : "settings-permissions-light.png"))
        }
        app.settingsPane = .permissions
        try writeSnapshot(
            SettingsView(app: app, client: client),
            size: NSSize(width: 760, height: 520),
            appearance: .aqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("settings-permissions-window-light.png"))
        app.settingsPane = .general

        let toast = MenuBarToast.ToastState()
        toast.shown = true
        toast.tint = Palette.sun
        toast.notice = AutomationDenial(appName: "Safari", bundleID: "com.apple.Safari", at: Date()).notice
        for dark in [false, true] {
            try writeSnapshot(
                MenuBarToast.ToastBody(state: toast),
                size: NSSize(width: 360, height: 96),
                appearance: dark ? .darkAqua : .aqua,
                backdrop: NSColor(hex: dark ? 0x141518 : 0xE0E1E5),
                to: dir.appendingPathComponent(dark ? "toast-permission-dark.png" : "toast-permission-light.png"))
        }

        let rows = try JSONDecoder().decode(
            [SearchHit].self,
            from: Data(
                """
                [
                    {"id":"why-article","type":"article","captured_at":"2026-05-17T10:00:00Z","title":"The science of memory","space":"inbox","source_url":"https://example.com/memory","enrichment_status":"failed"},
                    {"id":"why-kept","type":"note","captured_at":"2026-05-16T10:00:00Z","title":"Kyoto itinerary","space":"travel","intent":"Plan the first morning."},
                    {"id":"why-video","type":"video","captured_at":"2026-05-15T10:00:00Z","title":"How to shoot on film","space":"inbox","source_url":"https://www.youtube.com/watch?v=example"},
                    {"id":"why-image","type":"image","captured_at":"2026-05-14T10:00:00Z","title":"Book cover studies","space":"design","intent":"Type pairing ideas."}
                ]
                """.utf8))
        let failed = try JSONDecoder().decode(
            CaptureItemResponse.self,
            from: Data(
                #"{"frontmatter":{"id":"why-article","type":"article","space":"inbox","captured_at":"2026-05-17T10:00:00Z","title":"The science of memory","source_url":"https://example.com/memory","enrichment_status":"failed"}}"#
                    .utf8))
        let previousTab = app.tab
        app.tab = .library
        app.selectedCaptureID = failed.frontmatter.id
        for (name, editing, dark) in [
            ("library-add-why-light", nil, false), ("library-add-why-open-light", "why-video", false),
            ("library-add-why-open-dark", "why-video", true),
        ] as [(String, String?, Bool)] {
            try writeSnapshot(
                WorkspaceLayout(app: app, client: client, sidebarVisible: .constant(false)) {
                    LibraryPanes(app: app, items: rows, loaded: true, editingWhyID: editing) {
                        ItemCard(app: app, client: client, captureID: app.selectedCaptureID, item: failed)
                    }
                },
                size: NSSize(width: 900, height: 560),
                appearance: dark ? .darkAqua : .aqua,
                backdrop: NSColor(Palette.ground),
                to: dir.appendingPathComponent(name + ".png"))
        }
        try writeSnapshot(
            ItemCard(app: app, client: client, captureID: failed.frontmatter.id, item: failed),
            size: NSSize(width: 560, height: 520),
            appearance: .darkAqua,
            backdrop: NSColor(Palette.ground),
            to: dir.appendingPathComponent("item-not-processed-dark.png"))
        app.tab = previousTab
        app.selectedCaptureID = nil
    }

    private static func decodedSettings(_ json: String) -> SettingsResponse? {
        try? JSONDecoder().decode(SettingsResponse.self, from: Data(json.utf8))
    }

    static func writeSnapshot<V: View>(
        _ view: V,
        size: NSSize,
        appearance: NSAppearance.Name,
        backdrop: NSColor,
        to url: URL
    ) throws {
        let wrapped = ZStack {
            Color(nsColor: backdrop)
            view
        }
        .frame(width: size.width, height: size.height)

        let host = NSHostingView(rootView: wrapped)
        host.frame = NSRect(origin: .zero, size: size)
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.appearance = NSAppearance(named: appearance)
        window.backgroundColor = backdrop
        window.contentView = host
        host.layoutSubtreeIfNeeded()

        let scale: CGFloat = 2.0
        guard
            let rep = NSBitmapImageRep(
                bitmapDataPlanes: nil,
                pixelsWide: Int(size.width * scale),
                pixelsHigh: Int(size.height * scale),
                bitsPerSample: 8,
                samplesPerPixel: 4,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: .deviceRGB,
                bytesPerRow: 0,
                bitsPerPixel: 0
            )
        else {
            throw NSError(domain: "UISnapshotRenderer", code: 1, userInfo: [NSLocalizedDescriptionKey: "Failed to allocate bitmap"])
        }
        rep.size = size
        host.cacheDisplay(in: host.bounds, to: rep)
        guard let png = rep.representation(using: .png, properties: [:]) else {
            throw NSError(domain: "UISnapshotRenderer", code: 2, userInfo: [NSLocalizedDescriptionKey: "Failed to encode PNG"])
        }
        try png.write(to: url)
    }

    private static func decodedPreview(_ json: String) -> PreviewResponse? {
        try? JSONDecoder().decode(PreviewResponse.self, from: Data(json.utf8))
    }

    private static func makeSampleThumbnailPNG() -> Data {
        let size = NSSize(width: 88, height: 64)
        let image = NSImage(size: size)
        image.lockFocus()
        NSColor(hex: 0x262930).setFill()
        NSRect(origin: .zero, size: size).fill()
        NSColor(hex: 0x225688).setFill()
        NSBezierPath(roundedRect: NSRect(x: 12, y: 16, width: 64, height: 32), xRadius: 6, yRadius: 6).fill()
        image.unlockFocus()
        return ContextGrabber.pngData(from: image) ?? Data()
    }
}
