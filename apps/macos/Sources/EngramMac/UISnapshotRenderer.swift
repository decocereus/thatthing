import AppKit
import SwiftUI

/// Dev-only offscreen PNG snapshot renderer triggered when `ENGRAM_DEV_SNAPSHOT_DIR` is set.
/// Renders key SwiftUI surfaces completely offscreen (no windows shown, no Desktop Space needed,
/// no daemon or Keychain touched) so automated verification and agents can visually inspect real
/// rendered pixels even when Desktop 3 is offscreen.
@MainActor
enum UISnapshotRenderer {
    static func renderAll(to directoryPath: String) throws {
        let dir = URL(fileURLWithPath: directoryPath, isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        Typeface.registerBundledFonts()

        let client = DaemonClient(baseURLString: "http://127.0.0.1:9")
        let app = AppModel(client: client)

        // 1. Quick Capture with YouTube video link card (dark & light)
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
            backdrop: NSColor(hex: 0x161618),
            to: dir.appendingPathComponent("capture-youtube-dark.png")
        )
        try writeSnapshot(
            CaptureView(model: youtubeModel, presentation: shown, app: app, choose: { _ in }, notNow: {}),
            size: captureSize,
            appearance: .aqua,
            backdrop: NSColor(hex: 0xD8D8DE),
            to: dir.appendingPathComponent("capture-youtube-light.png")
        )

        // 2. Quick Capture with link loading skeleton + remove button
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
            backdrop: NSColor(hex: 0x161618),
            to: dir.appendingPathComponent("capture-loading-dark.png")
        )

        // 3. Quick Capture with screenshot card + highlight quote + remove buttons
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
            backdrop: NSColor(hex: 0x161618),
            to: dir.appendingPathComponent("capture-image-and-quote-dark.png")
        )

        // 4. Save-and-Ask handoff view
        let askModel = CaptureModel(client: client)
        askModel.enterAskView(spaceSlug: "building", captureID: "01SNAPSHOT")
        try writeSnapshot(
            CaptureView(model: askModel, presentation: shown, app: app, choose: { _ in }, notNow: {}),
            size: NSSize(width: CaptureMetrics.width + CaptureMetrics.margin * 2, height: 220),
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x161618),
            to: dir.appendingPathComponent("capture-ask-after-dark.png")
        )

        // 5. Settings -> Capture pane
        app.settingsPane = .capture
        try writeSnapshot(
            SettingsView(app: app, client: client),
            size: NSSize(width: 760, height: 520),
            appearance: .darkAqua,
            backdrop: NSColor(hex: 0x1E1E1E),
            to: dir.appendingPathComponent("settings-capture-dark.png")
        )

        // 6. Video transcription Settings — reusing on-disk model vs explicit download confirmation
        if let reuseSettings = decodedSettings(
            #"{"decisions":{"provider":"auto","link_threshold":0.72},"active_decisions_provider":"local","agent_bridge":{},"sync":{"enabled":false,"token_in_keychain":false},"video_transcription":{"enabled":true,"provider":"auto"},"video_transcription_status":{"apple_silicon":true,"detected_models":[{"engine":"cohere-mlx","name":"Cohere Transcribe 2 (8-bit MLX)","path":"/Users/demo/.cache/huggingface/hub/cohere","source":"HuggingFace cache","size_bytes":2410000000,"runtime_ready":true},{"engine":"whisper-cli","name":"Whisper Large v3 Turbo (q5_0)","path":"/Users/demo/models/ggml-large-v3-turbo-q5_0.bin","source":"Dex Editor","size_bytes":547000000,"runtime_ready":true}],"active_engine":"cohere-mlx","ready":true,"cohere_model_present":true,"cohere_runtime_ready":true,"cohere_model_id":"mlx-community/cohere-transcribe-2.0-8bit","cohere_download_size_gb":2.4,"missing_tools":[],"download":{"status":"idle"}}}"#
        ) {
            try writeSnapshot(
                VideoTranscriptionSettingsView(client: client, initialSettings: reuseSettings)
                    .padding(24)
                    .background(Palette.ground),
                size: NSSize(width: 580, height: 190),
                appearance: .darkAqua,
                backdrop: NSColor(hex: 0x1E1E1E),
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
                backdrop: NSColor(hex: 0x1E1E1E),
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
    }

    private static func decodedSettings(_ json: String) -> SettingsResponse? {
        try? JSONDecoder().decode(SettingsResponse.self, from: Data(json.utf8))
    }

    private static func writeSnapshot<V: View>(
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
        NSColor(hex: 0x0A84FF).setFill()
        NSBezierPath(roundedRect: NSRect(x: 12, y: 16, width: 64, height: 32), xRadius: 6, yRadius: 6).fill()
        image.unlockFocus()
        return ContextGrabber.pngData(from: image) ?? Data()
    }
}
