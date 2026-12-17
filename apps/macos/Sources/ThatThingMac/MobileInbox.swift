import AppKit
import SwiftUI
import ThatThingCaptureKit

enum MobileEnvelope {
    static func load(_ url: URL) async throws -> CaptureRequestPayload {
        let attributes = try url.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey, .isSymbolicLinkKey])
        let maxSize = 12 * 1024 * 1024
        guard attributes.isRegularFile == true, attributes.isSymbolicLink == false,
            let size = attributes.fileSize, size <= maxSize
        else { throw CocoaError(.fileReadCorruptFile) }
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        guard let data = try handle.read(upToCount: maxSize + 1), data.count <= maxSize else {
            throw CocoaError(.fileReadCorruptFile)
        }
        let item = try CaptureEnvelope.decode(data)
        guard item.fileName == url.lastPathComponent else { throw CocoaError(.fileReadCorruptFile) }
        if let raw = item.sourceURL {
            guard let source = URL(string: raw), ["https", "http"].contains(source.scheme?.lowercased() ?? ""),
                source.host != nil
            else { throw CocoaError(.fileReadCorruptFile) }
        }
        var payload = CaptureRequestPayload(
            mobileId: item.id, mobileCreatedAt: item.createdAt,
            content: item.content.isEmpty ? item.sourceURL ?? "" : item.content,
            intent: item.intent, sourceUrl: item.sourceURL, skipEnrich: true)
        if let encoded = item.imagePNGBase64 {
            guard let png = Data(base64Encoded: encoded), png.starts(with: [137, 80, 78, 71, 13, 10, 26, 10]) else {
                throw CocoaError(.fileReadCorruptFile)
            }
            payload.captureType = "screenshot"
            payload.attachmentBase64 = encoded
            payload.attachmentExt = "png"
            payload.ocrText = await ScreenshotOCR.recognizeText(png: png)
        }
        return payload
    }
}

@MainActor
final class MobileInbox: ObservableObject {
    private let client: DaemonClient
    private let key = "mobileInboxPath"
    @Published private(set) var folder: URL?
    @Published private(set) var busy = false
    @Published private(set) var message: String?
    private var monitor: Task<Void, Never>?

    init(client: DaemonClient) {
        self.client = client
    }

    func start() {
        guard !DevSpace.isOn, monitor == nil else { return }
        if let path = UserDefaults.standard.string(forKey: key) { folder = URL(fileURLWithPath: path) }
        monitor = Task { [weak self] in
            while !Task.isCancelled {
                await self?.scan()
                try? await Task.sleep(for: .seconds(60))
            }
        }
    }

    func choose() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.prompt = "Import from folder"
        panel.message =
            "Choose the private Files folder used by That Thing on iPhone. This Mac will import new shares every minute. Originals stay in the folder."
        guard panel.runModal() == .OK, let url = panel.url else { return }
        UserDefaults.standard.set(url.path, forKey: key)
        folder = url
        Task { await scan() }
    }

    func stop() {
        folder = nil
        message = nil
        UserDefaults.standard.removeObject(forKey: key)
    }

    func scan() async {
        guard !busy, let folder, let vault = client.status?.vaultDir, !vault.isEmpty else { return }
        guard client.status?.supportsScopedRecall == true else {
            message = "Restart That Thing to import."
            return
        }
        busy = true
        defer { busy = false }
        do {
            let receipts = URL(fileURLWithPath: vault).appendingPathComponent(".thatthing/mobile-receipts")
            let files = try await Task.detached(priority: .utility) {
                try FileManager.default.createDirectory(at: receipts, withIntermediateDirectories: true)
                return try FileManager.default.contentsOfDirectory(
                    at: folder, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles]
                )
                .filter { $0.pathExtension == "thatthingcapture" }
            }.value
            var saved = 0
            var failures = 0
            for file in files {
                let receipt = receipts.appendingPathComponent(file.lastPathComponent)
                guard !FileManager.default.fileExists(atPath: receipt.path) else { continue }
                do {
                    let payload = try await MobileEnvelope.load(file)
                    guard self.folder == folder, client.status?.vaultDir == vault else { return }
                    let item = try await client.submitCapture(payload)
                    try Data(item.frontmatter.id.utf8).write(to: receipt, options: .atomic)
                    saved += 1
                } catch {
                    failures += 1
                    Diagnostics.log("mobile_import_failed", level: "warn", fields: ["reason": error.localizedDescription])
                }
            }
            message = failures > 0 ? "\(failures) failed. Check the folder and retry." : (saved > 0 ? "Imported \(saved)" : "Up to date")
        } catch {
            message = error.localizedDescription
        }
    }
}

struct MobileInboxSettings: View {
    @ObservedObject var inbox: MobileInbox

    var body: some View {
        SettingRow(
            title: "iPhone imports",
            detail: inbox.folder.map {
                "\($0.lastPathComponent) · \(inbox.message ?? "Checking for shares")"
            } ?? "Choose a private Files folder. Copies here are outside That Thing encryption."
        ) {
            if inbox.folder != nil {
                Button("Import now") { Task { await inbox.scan() } }.buttonStyle(.outlineSmall).disabled(inbox.busy)
                Button("Disconnect") { inbox.stop() }.buttonStyle(.outlineSmall).disabled(inbox.busy)
            } else {
                Button("Choose folder…") { inbox.choose() }.buttonStyle(.outlineSmall)
            }
        }
    }
}
