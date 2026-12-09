import CoreGraphics
import Foundation
import ImageIO
import Vision

/// On-device text recognition for screenshots with Apple's Vision framework. Nothing leaves the Mac.
enum ScreenshotOCR {
    static let maxCharacters = 12_000

    /// The text in an image (PNG or any format ImageIO reads), top to bottom and left to right.
    /// Nil when the image can't be decoded, recognition fails, or no text is found.
    /// Runs on a GCD background queue (off the main thread and cooperative pool); cancelling the
    /// calling task stops recognition.
    static func recognizeText(png: Data) async -> String? {
        let request = RecognitionRequest()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                DispatchQueue.global(qos: .userInitiated).async {
                    let text = autoreleasepool {
                        recognize(png, with: request)
                    }
                    continuation.resume(returning: text)
                }
            }
        } onCancel: {
            request.cancel()
        }
    }

    private static func recognize(_ data: Data, with request: RecognitionRequest) -> String? {
        guard !request.isCancelled,
            let source = CGImageSourceCreateWithData(data as CFData, nil),
            let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
        else { return nil }
        let handler = VNImageRequestHandler(cgImage: image, options: [:])
        guard request.beginPerform() else { return nil }
        guard (try? handler.perform([request.vision])) != nil, !request.isCancelled else { return nil }
        return clean(lines(from: request.vision.results ?? []))
    }

    /// Recognized lines in reading order, with an empty string where a wide vertical gap
    /// separates two blocks of text.
    private static func lines(from observations: [VNRecognizedTextObservation]) -> [String] {
        let items = observations.compactMap { obs -> (box: CGRect, text: String)? in
            guard let text = obs.topCandidates(1).first?.string else { return nil }
            return (obs.boundingBox, text)
        }
        guard !items.isEmpty else { return [] }

        // Vision's boxes are normalized with the origin at the bottom left. Group boxes whose
        // vertical centers are within half a line of each other into one row, rows top to bottom.
        let byTop = items.sorted { $0.box.midY > $1.box.midY }
        var rows: [[(box: CGRect, text: String)]] = []
        for item in byTop {
            if let last = rows.last?.first,
                abs(last.box.midY - item.box.midY) < min(last.box.height, item.box.height) / 2
            {
                rows[rows.count - 1].append(item)
            } else {
                rows.append([item])
            }
        }

        var out: [String] = []
        var previous: CGRect?
        for row in rows {
            let ordered = row.sorted { $0.box.minX < $1.box.minX }
            let rowBox = ordered.map(\.box).reduce(ordered[0].box) { $0.union($1) }
            if let previous, previous.minY - rowBox.maxY > max(previous.height, rowBox.height) * 1.5 {
                out.append("")
            }
            out.append(contentsOf: ordered.map(\.text))
            previous = rowBox
        }
        return out
    }

    /// Trims lines, keeps at most one blank line between blocks, and caps the output at
    /// `maxCharacters` on a line boundary (slicing only if the very first line exceeds the cap).
    /// Nil when nothing readable is left.
    static func clean(_ lines: [String]) -> String? {
        var kept: [String] = []
        var count = 0
        for raw in lines {
            let line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if line.isEmpty {
                if let last = kept.last, !last.isEmpty, count + 1 < maxCharacters {
                    kept.append("")
                    count += 1
                }
                continue
            }
            let sep = kept.isEmpty ? 0 : 1
            if count + sep + line.count > maxCharacters {
                if kept.isEmpty {
                    kept.append(String(line.prefix(maxCharacters)))
                }
                break
            }
            kept.append(line)
            count += sep + line.count
        }
        while kept.last?.isEmpty == true { kept.removeLast() }
        let text = kept.joined(separator: "\n")
        return text.isEmpty ? nil : text
    }
}

/// A configured text request shared between the recognizing thread and the cancel handler.
/// Guards state transitions so a cancellation before `perform(_:)` skips Vision work entirely.
private final class RecognitionRequest: @unchecked Sendable {
    let vision: VNRecognizeTextRequest
    private let lock = NSLock()
    private var cancelled = false
    private var running = false

    var isCancelled: Bool {
        lock.withLock { cancelled }
    }

    init() {
        vision = VNRecognizeTextRequest()
        vision.recognitionLevel = .accurate
        vision.usesLanguageCorrection = true
        vision.automaticallyDetectsLanguage = true
    }

    /// Transitions from pending to running. Returns false if already cancelled.
    func beginPerform() -> Bool {
        lock.withLock {
            guard !cancelled else { return false }
            running = true
            return true
        }
    }

    func cancel() {
        let shouldCancelVision = lock.withLock { () -> Bool in
            cancelled = true
            return running
        }
        if shouldCancelVision {
            vision.cancel()
        }
    }
}
