import Foundation
import UniformTypeIdentifiers

/// What arrived through the share sheet, reduced to the three things That Thing keeps.
public struct SharedPayload: Equatable, Sendable {
    public var text: String?
    public var url: URL?
    public var imagePNG: Data?

    public init(text: String? = nil, url: URL? = nil, imagePNG: Data? = nil) {
        self.text = text
        self.url = url
        self.imagePNG = imagePNG
    }

    public var isEmpty: Bool {
        (text?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) && url == nil && imagePNG == nil
    }
}

public enum SharedItemLoader {
    /// Reads the first web link, the first text and the first image out of the shared attachments.
    @MainActor
    public static func load(from providers: [NSItemProvider]) async -> SharedPayload {
        var payload = SharedPayload()
        for provider in providers {
            if payload.url == nil, provider.hasItemConformingToTypeIdentifier(UTType.url.identifier),
                let url = await loadURL(provider)
            {
                if url.isFileURL {
                    if payload.imagePNG == nil, let data = try? Data(contentsOf: url) {
                        payload.imagePNG = ImageNormalizer.png(from: data)
                    }
                } else {
                    payload.url = url
                }
            }
            if payload.imagePNG == nil, provider.hasItemConformingToTypeIdentifier(UTType.image.identifier),
                let data = await loadData(provider, type: .image)
            {
                payload.imagePNG = ImageNormalizer.png(from: data)
            }
            if payload.text == nil, !provider.hasItemConformingToTypeIdentifier(UTType.url.identifier),
                provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier),
                let text = await loadText(provider)
            {
                payload.text = text
            }
        }
        if payload.url == nil, let text = payload.text, let link = CaptureDraft.webURL(in: text) {
            payload.url = link
            payload.text = nil
        }
        return payload
    }

    @MainActor
    private static func loadURL(_ provider: NSItemProvider) async -> URL? {
        await withCheckedContinuation { continuation in
            _ = provider.loadObject(ofClass: NSURL.self) { object, _ in
                continuation.resume(returning: (object as? NSURL).flatMap { $0 as URL })
            }
        }
    }

    @MainActor
    private static func loadText(_ provider: NSItemProvider) async -> String? {
        await withCheckedContinuation { continuation in
            _ = provider.loadObject(ofClass: NSString.self) { object, _ in
                continuation.resume(returning: (object as? NSString).map { $0 as String })
            }
        }
    }

    @MainActor
    private static func loadData(_ provider: NSItemProvider, type: UTType) async -> Data? {
        await withCheckedContinuation { continuation in
            _ = provider.loadDataRepresentation(forTypeIdentifier: type.identifier) { data, _ in
                continuation.resume(returning: data)
            }
        }
    }
}
