import AppKit
import SwiftUI
import XCTest

@testable import EngramMac

private final class MockDaemonURLProtocol: URLProtocol {
    static let lock = NSLock()
    static var handler: ((URLRequest) throws -> (Int, [String: String], Data))?

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        Self.lock.lock()
        let currentHandler = Self.handler
        Self.lock.unlock()

        guard let currentHandler else {
            client?.urlProtocol(self, didFailWithError: URLError(.badServerResponse))
            return
        }
        do {
            let (status, headers, data) = try currentHandler(request)
            let url = request.url ?? URL(string: "http://127.0.0.1:47821")!
            let response = HTTPURLResponse(
                url: url,
                statusCode: status,
                httpVersion: "HTTP/1.1",
                headerFields: headers
            )!
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: data)
            client?.urlProtocolDidFinishLoading(self)
        } catch {
            client?.urlProtocol(self, didFailWithError: error)
        }
    }

    override func stopLoading() {}
}

final class HeadlessUITests: XCTestCase {
    @MainActor
    func testDockFollowsLastWindowAndRespectsPreferenceAndDevSpace() throws {
        _ = NSApplication.shared
        let suite = "DockVisibilityTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let main = NSWindow(contentRect: .zero, styleMask: .titled, backing: .buffered, defer: true)
        let settings = NSWindow(contentRect: .zero, styleMask: .titled, backing: .buffered, defer: true)
        var dock = DockVisibility()
        dock.openWindows.insert(main)
        dock.openWindows.insert(main)
        dock.openWindows.insert(settings)
        dock.openWindows.remove(main)
        XCTAssertEqual(dock.activationPolicy(inDevSpace: false, defaults: defaults), .regular)
        dock.openWindows.remove(settings)
        XCTAssertEqual(dock.activationPolicy(inDevSpace: false, defaults: defaults), .accessory)

        dock.openWindows.insert(main)
        XCTAssertEqual(dock.activationPolicy(inDevSpace: false, defaults: defaults), .regular)
        defaults.set(true, forKey: DockVisibility.keepInDockKey)
        XCTAssertEqual(dock.activationPolicy(inDevSpace: true, defaults: defaults), .accessory)
        dock.openWindows.remove(main)
        XCTAssertEqual(dock.activationPolicy(inDevSpace: false, defaults: defaults), .regular)
    }

    private func makeMockSession(
        handler: @escaping (URLRequest) throws -> (Int, [String: String], Data)
    ) -> URLSession {
        MockDaemonURLProtocol.lock.lock()
        MockDaemonURLProtocol.handler = handler
        MockDaemonURLProtocol.lock.unlock()

        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [MockDaemonURLProtocol.self]
        return URLSession(configuration: config)
    }

    override func tearDown() {
        MockDaemonURLProtocol.lock.lock()
        MockDaemonURLProtocol.handler = nil
        MockDaemonURLProtocol.lock.unlock()
        super.tearDown()
    }

    func testDefensiveDecodingHandlesMissingNullBlankFloatAndMistypedFields() throws {
        let noisyStatus = """
            {
              "version": "0.2.0",
              "capture_count": 12.9,
              "pinned_count": "not-a-number",
              "embedding_model": "   ",
              "decisions_provider": null,
              "space_counts": [
                { "slug": "video-editing", "name": "   ", "count": 4.0 }
              ]
            }
            """.data(using: .utf8)!

        let status = try JSONDecoder().decode(DaemonStatus.self, from: noisyStatus)
        XCTAssertEqual(status.version, "0.2.0")
        XCTAssertEqual(status.captureCount, 12)
        XCTAssertEqual(status.pinnedCount, 0)
        XCTAssertNil(status.embeddingModel)
        XCTAssertNil(status.decisionsProvider)
        XCTAssertEqual(status.spaceCounts.first?.name, "Video Editing")
        XCTAssertEqual(status.spaceCounts.first?.count, 4)

        let noisyHit = """
            {
              "id": "  ",
              "type": 999,
              "title": "Demo",
              "author": "   ",
              "duration_secs": 95.8,
              "pinned": "yes",
              "status": "",
              "link_count": 3.0
            }
            """.data(using: .utf8)!
        let hit = try JSONDecoder().decode(SearchHit.self, from: noisyHit)
        XCTAssertFalse(hit.id.isEmpty, "blank id falls back to generated UUID")
        XCTAssertEqual(hit.type, "link")
        XCTAssertNil(hit.author)
        XCTAssertEqual(hit.durationSecs, 95)
        XCTAssertFalse(hit.pinned)
        XCTAssertEqual(hit.status, "active")
        XCTAssertEqual(hit.linkCount, 3)

        let preview = try JSONDecoder().decode(
            PreviewResponse.self,
            from: #"{"url":"https://example.com","capture_type":"article","duration_secs":120.4}"#.data(using: .utf8)!
        )
        XCTAssertEqual(preview.captureType, "article")
        XCTAssertEqual(preview.durationSecs, 120)

        let harness = try JSONDecoder().decode(
            HarnessReport.self,
            from: #"{"display_name":"Claude Code","detected":true,"engram_connected":true}"#.data(using: .utf8)!
        )
        XCTAssertEqual(harness.slug, "claude-code")
        XCTAssertTrue(harness.isEngramConnected)
        XCTAssertEqual(AgentCatalog.info(forBridgeID: "claude")?.slug, "claude-code")
    }

    @MainActor
    func testDaemonClientPaginationStructuredErrorsAndV1Paths() async throws {
        var seenPaths: [String] = []
        let session = makeMockSession { req in
            let url = req.url!
            let path = url.path
            let query = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
            seenPaths.append(path)

            if path == "/api/v1/captures" {
                let cursor = query.first(where: { $0.name == "cursor" })?.value
                if cursor == nil {
                    let body =
                        #"[{"id":"01A","type":"note","title":"First","space":"inbox","intent":"","captured_at":"2026-12-09T02:00:00Z"}]"#
                        .data(using: .utf8)!
                    return (200, ["Content-Type": "application/json", "X-Next-Cursor": "cur_page_2"], body)
                } else if cursor == "cur_page_2" {
                    let body =
                        #"[{"id":"01B","type":"note","title":"Second","space":"inbox","intent":"","captured_at":"2026-12-09T01:00:00Z"}]"#
                        .data(using: .utf8)!
                    return (200, ["Content-Type": "application/json"], body)
                } else {
                    let body = #"{"code":"invalid_cursor","error":"invalid pagination cursor"}"#.data(using: .utf8)!
                    return (400, ["Content-Type": "application/json"], body)
                }
            }
            if path == "/api/v1/activity" {
                let body = #"[{"capture_id":"01A","access_count":2,"agent_reads":1,"last_agent":"claude-code"}]"#.data(using: .utf8)!
                return (200, ["Content-Type": "application/json", "X-Next-Cursor": "act_2"], body)
            }
            if path == "/api/v1/captures/NOPE" {
                let body = #"{"code":"not_found","error":"capture not found"}"#.data(using: .utf8)!
                return (404, ["Content-Type": "application/json"], body)
            }
            return (200, ["Content-Type": "application/json"], Data("{}".utf8))
        }

        let client = DaemonClient(baseURLString: "http://127.0.0.1:47821", session: session)

        let page1 = try await client.fetchCapturesPage(CaptureQuery(limit: 1))
        XCTAssertEqual(page1.items.map(\.id), ["01A"])
        XCTAssertEqual(page1.nextCursor, "cur_page_2")

        let page2 = try await client.fetchCapturesPage(CaptureQuery(limit: 1), cursor: page1.nextCursor)
        XCTAssertEqual(page2.items.map(\.id), ["01B"])
        XCTAssertNil(page2.nextCursor)

        let activity = try await client.fetchActivityPage(limit: 1)
        XCTAssertEqual(activity.items.first?.captureID, "01A")
        XCTAssertEqual(activity.nextCursor, "act_2")

        do {
            _ = try await client.fetchCapturesPage(CaptureQuery(limit: 1), cursor: "bad")
            XCTFail("expected DaemonError for invalid cursor")
        } catch let error as DaemonError {
            XCTAssertEqual(error.status, 400)
            XCTAssertEqual(error.code, "invalid_cursor")
            XCTAssertEqual(error.message, "invalid pagination cursor")
        }

        do {
            _ = try await client.fetchCaptureDetail(id: "NOPE")
            XCTFail("expected DaemonError for missing capture")
        } catch let error as DaemonError {
            XCTAssertEqual(error.status, 404)
            XCTAssertEqual(error.code, "not_found")
            XCTAssertEqual(error.message, "capture not found")
        }

        XCTAssertTrue(seenPaths.allSatisfy { $0.hasPrefix("/api/v1/") }, "expected /api/v1/* calls, got \(seenPaths)")
    }

    @MainActor
    private func verifyHeadlessLayout<V: View>(_ view: V, size: NSSize = NSSize(width: 960, height: 640)) {
        let host = NSHostingView(rootView: view)
        host.frame = NSRect(origin: .zero, size: size)
        host.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(host.bounds.width, 0)
        XCTAssertGreaterThan(host.bounds.height, 0)
    }

    @MainActor
    func testLibraryFiltersAndOpeningARecentSave() {
        let app = AppModel(client: DaemonClient(baseURLString: "http://127.0.0.1:9"))
        app.reveal(captureID: "one")
        app.filterLibrary(by: .all)
        XCTAssertEqual(app.selectedCaptureID, "one")
        app.filterLibrary(by: .articles)
        XCTAssertNil(app.selectedCaptureID)
        app.tab = .ask
        app.ask.text = "a question in progress"
        app.reveal(captureID: "two")
        XCTAssertEqual(app.tab, .library)
        XCTAssertEqual(app.libraryKind, .all)
        XCTAssertEqual(app.selectedCaptureID, "two")
        XCTAssertEqual(app.ask.text, "a question in progress")
    }

    @MainActor
    func testHeadlessSwiftUISurfacesLayoutWithoutWindowServerSpaces() {
        let session = makeMockSession { req in
            let path = req.url?.path ?? ""
            if path.hasSuffix("/status") {
                return (200, ["Content-Type": "application/json"], Data(#"{"version":"0.1.0","capture_count":0,"space_counts":[]}"#.utf8))
            }
            if path.hasSuffix("/scan") {
                return (200, ["Content-Type": "application/json"], Data(#"{"harnesses":[]}"#.utf8))
            }
            return (200, ["Content-Type": "application/json"], Data("[]".utf8))
        }
        let client = DaemonClient(baseURLString: "http://127.0.0.1:47821", session: session)
        let app = AppModel(client: client)

        for tab in MainTab.allCases {
            app.tab = tab
            verifyHeadlessLayout(MainShell(app: app, client: client))
            verifyHeadlessLayout(MainShell(app: app, client: client, sidebarVisible: false), size: NSSize(width: 760, height: 520))
        }

        for pane in [SettingsPane.general, .agents, .profile, .sync] {
            app.settingsPane = pane
            verifyHeadlessLayout(SettingsView(app: app, client: client), size: NSSize(width: 720, height: 520))
        }

        verifyHeadlessLayout(OnboardingView(app: app, client: client, finish: {}), size: NSSize(width: 640, height: 520))

        let captureModel = CaptureModel(client: client)
        let presentation = CapturePresentation()
        verifyHeadlessLayout(
            CaptureView(model: captureModel, presentation: presentation, app: app, choose: { _ in }, notNow: {}),
            size: NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 280)
        )

        let preview = try? JSONDecoder().decode(
            PreviewResponse.self,
            from:
                #"{"url":"https://www.youtube.com/watch?v=O_zcc6Xl12g","title":"All Code Is Slop","domain":"youtube.com","duration_secs":1245,"capture_type":"video","suggested_space":"building"}"#
                .data(using: .utf8)!
        )
        captureModel.link = CaptureLinkCard(
            url: "https://www.youtube.com/watch?v=O_zcc6Xl12g",
            initialTitle: "All Code Is Slop",
            preview: preview,
            page: nil,
            loading: false,
            origin: .autoContext
        )
        captureModel.highlight = "A quoted line from the active page"
        verifyHeadlessLayout(
            CaptureView(model: captureModel, presentation: presentation, app: app, choose: { _ in }, notNow: {}),
            size: NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 340)
        )
    }

    @MainActor
    private func renderOffscreenPNG<V: View>(_ view: V, size: NSSize, appearance: NSAppearance.Name = .darkAqua) -> Data? {
        _ = NSApplication.shared
        Typeface.registerBundledFonts()
        let host = NSHostingView(rootView: view)
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.appearance = NSAppearance(named: appearance)
        window.contentView = host
        host.frame = NSRect(origin: .zero, size: size)
        host.layoutSubtreeIfNeeded()
        guard let rep = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return nil }
        host.cacheDisplay(in: host.bounds, to: rep)
        return rep.representation(using: .png, properties: [:])
    }

    @MainActor
    func testCaptureViewRendersAttachmentCardsAndUpdatesOnRemoval() {
        let session = makeMockSession { _ in
            (200, ["Content-Type": "application/json"], Data("{}".utf8))
        }
        let client = DaemonClient(baseURLString: "http://127.0.0.1:9", session: session)
        let app = AppModel(client: client)
        let model = CaptureModel(client: client)
        let presentation = CapturePresentation()
        presentation.shown = true

        model.link = CaptureLinkCard(
            url: "https://www.youtube.com/watch?v=O_zcc6Xl12g",
            initialTitle: "All Code Is Slop",
            preview: nil,
            page: nil,
            loading: false,
            origin: .autoContext
        )
        let tinyPNG = Data([
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
            0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41,
            0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
            0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
            0x42, 0x60, 0x82,
        ])
        model.image = CaptureImageCard(
            png: tinyPNG,
            thumbnail: NSImage(data: tinyPNG),
            source: "Screenshot",
            ocrText: "Demo slide",
            ocrDone: true,
            origin: .user
        )
        model.highlight = "Highlighted line from active tab"

        let size = NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 380)
        let render = {
            self.renderOffscreenPNG(
                CaptureView(model: model, presentation: presentation, app: app, choose: { _ in }, notNow: {}),
                size: size
            )
        }

        let withAll = render()
        XCTAssertNotNil(withAll)
        XCTAssertGreaterThan(withAll?.count ?? 0, 500)

        model.removeLink()
        XCTAssertNil(model.link)
        let withoutLink = render()
        XCTAssertNotNil(withoutLink)
        XCTAssertNotEqual(withAll, withoutLink, "Removing link card must visually update CaptureView")

        model.removeImage()
        XCTAssertNil(model.image)
        let withoutImage = render()
        XCTAssertNotNil(withoutImage)
        XCTAssertNotEqual(withoutLink, withoutImage, "Removing image card must visually update CaptureView")

        model.removeHighlight()
        XCTAssertNil(model.highlight)
        let withoutHighlight = render()
        XCTAssertNotNil(withoutHighlight)
        XCTAssertNotEqual(withoutImage, withoutHighlight, "Removing highlight quote must visually update CaptureView")

        model.enterAskView(spaceSlug: "building", captureID: "01CAP")
        let askRender = render()
        XCTAssertNotNil(askRender)
        XCTAssertGreaterThan(askRender?.count ?? 0, 500)
    }

    @MainActor
    func testVideoTranscriptionSettingsDecodeClientCallsAndOffscreenRender() async throws {
        let reuseJSON = #"""
            {
              "decisions": { "provider": "auto", "link_threshold": 0.72 },
              "active_decisions_provider": "local",
              "agent_bridge": {},
              "sync": { "enabled": false, "token_in_keychain": false },
              "video_transcription": { "enabled": true, "provider": "auto" },
              "video_transcription_status": {
                "apple_silicon": true,
                "detected_models": [
                  {
                    "engine": "cohere-mlx",
                    "name": "Cohere Transcribe 2 (8-bit MLX)",
                    "path": "/tmp/fake-cohere",
                    "source": "HuggingFace cache",
                    "size_bytes": 2410000000,
                    "runtime_ready": true
                  }
                ],
                "active_engine": "cohere-mlx",
                "ready": true,
                "cohere_model_present": true,
                "cohere_runtime_ready": true,
                "cohere_model_id": "mlx-community/cohere-transcribe-2.0-8bit",
                "cohere_download_size_gb": 2.4,
                "missing_tools": [],
                "download": { "status": "idle" }
              }
            }
            """#
        let decoded = try JSONDecoder().decode(SettingsResponse.self, from: Data(reuseJSON.utf8))
        XCTAssertTrue(decoded.videoTranscription.enabled)
        XCTAssertTrue(decoded.videoTranscriptionStatus.ready)
        XCTAssertEqual(decoded.videoTranscriptionStatus.activeReadyModel?.source, "HuggingFace cache")
        XCTAssertEqual(decoded.videoTranscriptionStatus.activeReadyModel?.formattedSize, "2.4 GB")

        let seenLock = NSLock()
        var seen: [(String, String)] = []
        let session = makeMockSession { req in
            let path = req.url?.path ?? ""
            if path.hasPrefix("/api/v1/config/video-transcription") {
                seenLock.lock()
                seen.append((req.httpMethod ?? "", path))
                seenLock.unlock()
            }
            return (200, ["Content-Type": "application/json"], Data(reuseJSON.utf8))
        }
        let client = DaemonClient(baseURLString: "http://127.0.0.1:9", session: session)
        _ = try await client.patchVideoTranscription(VideoTranscriptionPatch(enabled: true, provider: "cohere-mlx"))
        _ = try await client.downloadVideoTranscriptionModel()
        _ = try await client.cancelVideoTranscriptionDownload()

        XCTAssertEqual(seen.map(\.0), ["PATCH", "POST", "POST"])
        XCTAssertEqual(
            seen.map(\.1),
            [
                "/api/v1/config/video-transcription",
                "/api/v1/config/video-transcription/download",
                "/api/v1/config/video-transcription/cancel-download",
            ])

        let reusePNG = renderOffscreenPNG(
            VideoTranscriptionSettingsView(client: client, initialSettings: decoded),
            size: NSSize(width: 560, height: 180)
        )
        let confirmPNG = renderOffscreenPNG(
            VideoTranscriptionSettingsView(client: client, initialSettings: decoded, initialConfirmingDownload: true),
            size: NSSize(width: 560, height: 240)
        )
        XCTAssertNotNil(reusePNG)
        XCTAssertNotNil(confirmPNG)
        XCTAssertNotEqual(reusePNG, confirmPNG)
    }
}
