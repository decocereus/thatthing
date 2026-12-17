import Foundation

/// What the user is about to save, before it gets an id and a timestamp.
public struct CaptureDraft: Equatable, Sendable {
    public var content: String
    public var intent: String
    public var sourceURL: URL?
    public var imagePNG: Data?

    public init(content: String = "", intent: String = "", sourceURL: URL? = nil, imagePNG: Data? = nil) {
        self.content = content
        self.intent = intent
        self.sourceURL = sourceURL
        self.imagePNG = imagePNG
    }

    /// Builds a draft from free text typed or pasted in the composer. A lone web link becomes the source URL.
    public static func fromComposer(text: String, intent: String, imagePNG: Data? = nil) -> CaptureDraft {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let link = webURL(in: trimmed)
        return CaptureDraft(
            content: trimmed,
            intent: intent.trimmingCharacters(in: .whitespacesAndNewlines),
            sourceURL: link,
            imagePNG: imagePNG
        )
    }

    /// Builds a draft from whatever another app shared.
    public static func fromShared(_ payload: SharedPayload, intent: String) -> CaptureDraft {
        let text = payload.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let url = payload.url ?? webURL(in: text)
        let content = text.isEmpty ? (url?.absoluteString ?? "") : text
        return CaptureDraft(
            content: content,
            intent: intent.trimmingCharacters(in: .whitespacesAndNewlines),
            sourceURL: url,
            imagePNG: payload.imagePNG
        )
    }

    public var isEmpty: Bool {
        content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && sourceURL == nil && imagePNG == nil
    }

    /// Returns the URL when the whole string is a single http(s) link.
    public static func webURL(in text: String) -> URL? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains(where: \.isWhitespace) else { return nil }
        guard let url = URL(string: trimmed), let scheme = url.scheme?.lowercased(),
            scheme == "http" || scheme == "https", url.host?.isEmpty == false
        else { return nil }
        return url
    }
}
