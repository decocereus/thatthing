import Foundation
import XCTest

@testable import ThatThingCaptureKit

final class Clock: @unchecked Sendable {
    private let lock = NSLock()
    private var current = Date(timeIntervalSince1970: 1_797_000_000)

    var now: Date { lock.withLock { current } }

    func advance(_ seconds: TimeInterval) { lock.withLock { current += seconds } }
}

final class CaptureQueueTests: XCTestCase {
    private var root: URL!
    private let clock = Clock()

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("thatthing-queue-\(UUID().uuidString)")
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root)
    }

    private func makeQueue(window: TimeInterval = 3600) -> CaptureQueue {
        let clock = clock
        return CaptureQueue(directory: root.appendingPathComponent("queue"), dedupWindow: window, now: { clock.now })
    }

    func testEnqueueWritesOneDurableFilePerCapture() throws {
        let queue = makeQueue()
        let result = try queue.enqueue(CaptureDraft(content: "note", intent: "why"))
        let envelope = try XCTUnwrap(result.envelope)
        let file = queue.pendingDirectory.appendingPathComponent(envelope.fileName)
        XCTAssertEqual(try CaptureEnvelope.decode(Data(contentsOf: file)), envelope)
        XCTAssertEqual(queue.pendingCount(), 1)

        let reopened = makeQueue()
        XCTAssertEqual(try reopened.pending(), [envelope])
    }

    func testRejectsEmptyDrafts() {
        XCTAssertThrowsError(try makeQueue().enqueue(CaptureDraft(content: " ", intent: "why"))) {
            XCTAssertEqual($0 as? CaptureQueueError, .empty)
        }
    }

    func testPendingIsOldestFirst() throws {
        let queue = makeQueue()
        let first = try XCTUnwrap(queue.enqueue(CaptureDraft(content: "a", intent: "")).envelope)
        clock.advance(5)
        let second = try XCTUnwrap(queue.enqueue(CaptureDraft(content: "b", intent: "")).envelope)
        XCTAssertEqual(try queue.pending().map(\.id), [first.id, second.id])
    }

    func testDuplicateWhileWaitingIsDropped() throws {
        let queue = makeQueue()
        let first = try queue.enqueue(CaptureDraft(content: "https://a.b", intent: "x", sourceURL: URL(string: "https://a.b")))
        let again = try queue.enqueue(CaptureDraft(content: "https://a.b", intent: "", sourceURL: URL(string: "https://a.b/")))
        XCTAssertEqual(again, .duplicate(existingID: try XCTUnwrap(first.envelope).id))
        XCTAssertEqual(queue.pendingCount(), 1)
    }

    func testNewIntentForWaitingCaptureMergesUnderNewID() throws {
        let queue = makeQueue()
        let first = try XCTUnwrap(queue.enqueue(CaptureDraft(content: "a", intent: "old")).envelope)
        clock.advance(30)
        let result = try queue.enqueue(CaptureDraft(content: "a", intent: "new"))
        guard case .merged(let merged) = result else { return XCTFail("expected merge, got \(result)") }
        XCTAssertNotEqual(merged.id, first.id)
        XCTAssertEqual(merged.createdAt, first.createdAt)
        XCTAssertEqual(try queue.pending().map(\.intent), ["new"])
    }

    func testDeliveredCaptureDedupsWithinWindowOnly() throws {
        let queue = makeQueue(window: 600)
        let first = try XCTUnwrap(queue.enqueue(CaptureDraft(content: "a", intent: "x")).envelope)
        try queue.markDelivered(first)
        XCTAssertEqual(queue.pendingCount(), 0)

        XCTAssertEqual(try queue.enqueue(CaptureDraft(content: "a", intent: "x")), .duplicate(existingID: first.id))
        XCTAssertEqual(try queue.enqueue(CaptureDraft(content: "a", intent: "")), .duplicate(existingID: first.id))
        if case .queued = try queue.enqueue(CaptureDraft(content: "a", intent: "different reason")) {
        } else {
            XCTFail("a new intent is new information")
        }

        clock.advance(601)
        let other = makeQueue(window: 600)
        try other.discard(id: try XCTUnwrap(other.pending().first).id)
        if case .queued = try other.enqueue(CaptureDraft(content: "a", intent: "x")) {
        } else {
            XCTFail("window elapsed")
        }
    }

    func testLedgerIsBounded() throws {
        let clock = clock
        let queue = CaptureQueue(directory: root, ledgerLimit: 3, now: { clock.now })
        for index in 0..<5 {
            let envelope = try XCTUnwrap(queue.enqueue(CaptureDraft(content: "\(index)", intent: "")).envelope)
            try queue.markDelivered(envelope)
        }
        let records = try JSONDecoder().decode([LedgerProbe].self, from: Data(contentsOf: queue.ledgerURL))
        XCTAssertEqual(records.count, 3)
    }

    func testCorruptPendingFileIsQuarantinedNotLost() throws {
        let queue = makeQueue()
        _ = try queue.enqueue(CaptureDraft(content: "good", intent: ""))
        let bad = queue.pendingDirectory.appendingPathComponent("\(UUID().uuidString).thatthingcapture")
        try Data("{not json".utf8).write(to: bad)
        XCTAssertEqual(try queue.pending().map(\.content), ["good"])
        XCTAssertTrue(FileManager.default.fileExists(atPath: queue.quarantineDirectory.appendingPathComponent(bad.lastPathComponent).path))
    }

    func testConcurrentEnqueuesOfSamePayloadKeepOne() throws {
        let queue = makeQueue()
        try FileManager.default.createDirectory(at: queue.directory, withIntermediateDirectories: true)
        DispatchQueue.concurrentPerform(iterations: 16) { _ in
            _ = try? queue.enqueue(CaptureDraft(content: "race", intent: "same"))
        }
        XCTAssertEqual(queue.pendingCount(), 1)
    }
}

private struct LedgerProbe: Decodable {
    var id: String
}
