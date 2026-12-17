import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers
import XCTest

@testable import ThatThingCaptureKit

final class FolderSyncTests: XCTestCase {
    private var root: URL!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("thatthing-sync-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root.appendingPathComponent("inbox"), withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root)
    }

    private var inbox: URL { root.appendingPathComponent("inbox") }

    private func visibleFiles() throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: inbox.path).sorted()
    }

    func testExportWritesCompleteFileAndIsIdempotent() throws {
        let exporter = FolderExporter(destination: inbox)
        let envelope = CaptureEnvelope(draft: CaptureDraft(content: "hello", intent: "why"))
        XCTAssertEqual(try exporter.export(envelope), .written)
        XCTAssertEqual(try exporter.export(envelope), .alreadyPresent)
        XCTAssertEqual(try visibleFiles(), [envelope.fileName])
        let written = try CaptureEnvelope.decode(Data(contentsOf: inbox.appendingPathComponent(envelope.fileName)))
        XCTAssertEqual(written, envelope)
    }

    func testFlushDeliversAllAndEmptiesQueue() throws {
        let queue = CaptureQueue(directory: root.appendingPathComponent("queue"))
        let ids = try (0..<3).map { try XCTUnwrap(queue.enqueue(CaptureDraft(content: "n\($0)", intent: "")).envelope).id }
        let report = CaptureSync.flush(queue, to: FolderExporter(destination: inbox))
        XCTAssertEqual(Set(report.delivered), Set(ids))
        XCTAssertTrue(report.failures.isEmpty)
        XCTAssertEqual(queue.pendingCount(), 0)
        XCTAssertEqual(try visibleFiles(), ids.map { "\($0).thatthingcapture" }.sorted())
        XCTAssertEqual(try queue.enqueue(CaptureDraft(content: "n0", intent: "")), .duplicate(existingID: ids[0]))
    }

    func testUnreachableFolderKeepsCapturesQueued() throws {
        let queue = CaptureQueue(directory: root.appendingPathComponent("queue"))
        _ = try queue.enqueue(CaptureDraft(content: "keep me", intent: ""))
        let report = CaptureSync.flush(queue, to: FolderExporter(destination: root.appendingPathComponent("missing")))
        XCTAssertEqual(report.delivered, [])
        XCTAssertEqual(report.failures.count, 1)
        XCTAssertEqual(queue.pendingCount(), 1)
    }

    func testSettingsRoundTripBookmarkAndSync() throws {
        let suite = "thatthing-tests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let settings = SyncFolderSettings(defaults: defaults)
        XCTAssertFalse(settings.isEnabled)

        try settings.enable(folder: inbox)
        XCTAssertTrue(settings.isEnabled)
        XCTAssertEqual(settings.folderName, "inbox")

        let queue = CaptureQueue(directory: root.appendingPathComponent("queue"))
        _ = try queue.enqueue(CaptureDraft(content: "via settings", intent: ""))
        let report = settings.sync(queue)
        XCTAssertEqual(report.delivered.count, 1)
        XCTAssertNotNil(settings.lastSync)
        XCTAssertNil(settings.lastError)

        settings.disable()
        XCTAssertFalse(settings.isEnabled)
        XCTAssertEqual(settings.sync(queue), SyncReport())
    }

    func testImageNormalizerProducesBoundedPNG() throws {
        let png = try XCTUnwrap(ImageNormalizer.png(from: makeJPEG(width: 3000, height: 1000), maxPixelSize: 1024))
        let source = try XCTUnwrap(CGImageSourceCreateWithData(png as CFData, nil))
        XCTAssertEqual(CGImageSourceGetType(source) as String?, UTType.png.identifier)
        let properties = try XCTUnwrap(CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any])
        XCTAssertEqual(properties[kCGImagePropertyPixelWidth] as? Int, 1024)
        XCTAssertNil(ImageNormalizer.png(from: Data("not an image".utf8)))
    }

    @MainActor
    func testSharedItemLoaderReadsURLTextAndImage() async throws {
        let providers = [
            NSItemProvider(object: NSURL(string: "https://example.com/post")!),
            NSItemProvider(object: "Interesting thread" as NSString),
            NSItemProvider(item: try makeJPEG(width: 40, height: 20) as NSData, typeIdentifier: UTType.jpeg.identifier),
        ]
        let payload = await SharedItemLoader.load(from: providers)
        XCTAssertEqual(payload.url?.absoluteString, "https://example.com/post")
        XCTAssertEqual(payload.text, "Interesting thread")
        XCTAssertNotNil(payload.imagePNG)
    }

    @MainActor
    func testSharedTextThatIsALinkBecomesTheURL() async {
        let payload = await SharedItemLoader.load(from: [NSItemProvider(object: "https://example.com/x" as NSString)])
        XCTAssertEqual(payload.url?.absoluteString, "https://example.com/x")
        XCTAssertNil(payload.text)
    }

    private func makeJPEG(width: Int, height: Int) throws -> Data {
        let context = try XCTUnwrap(
            CGContext(
                data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        context.setFillColor(CGColor(red: 0.2, green: 0.4, blue: 0.6, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        let image = try XCTUnwrap(context.makeImage())
        let output = NSMutableData()
        let destination = try XCTUnwrap(CGImageDestinationCreateWithData(output, UTType.jpeg.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(destination, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(destination))
        return output as Data
    }
}
