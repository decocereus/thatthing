import Foundation
import XCTest

@testable import ThatThingCaptureKit

final class CaptureEnvelopeTests: XCTestCase {
    func testEncodesExactV1SchemaWithCamelCaseKeys() throws {
        let id = UUID(uuidString: "6F1C2B8E-1D7A-4B57-9C55-3E0F5C2A9B10")!
        let date = Date(timeIntervalSince1970: 1_797_000_000)
        let draft = CaptureDraft(
            content: "A talk on local-first sync",
            intent: "Compare with our merge rules",
            sourceURL: URL(string: "https://example.com/talk?x=1"),
            imagePNG: Data([1, 2, 3])
        )
        let data = try CaptureEnvelope(draft: draft, id: id, createdAt: date).encoded()
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])

        XCTAssertEqual(
            Set(object.keys), ["version", "id", "createdAt", "content", "intent", "sourceURL", "imagePNGBase64"])
        XCTAssertEqual(object["version"] as? Int, 1)
        XCTAssertEqual(object["id"] as? String, "6F1C2B8E-1D7A-4B57-9C55-3E0F5C2A9B10")
        XCTAssertEqual(object["createdAt"] as? String, "2026-12-11T14:40:00Z")
        XCTAssertEqual(object["sourceURL"] as? String, "https://example.com/talk?x=1")
        XCTAssertEqual(object["imagePNGBase64"] as? String, "AQID")
        XCTAssertTrue(String(decoding: data, as: UTF8.self).contains("https://example.com"))
    }

    func testOmitsOptionalKeysWhenAbsent() throws {
        let envelope = CaptureEnvelope(draft: CaptureDraft(content: "just a thought", intent: ""))
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: envelope.encoded()) as? [String: Any])
        XCTAssertEqual(Set(object.keys), ["version", "id", "createdAt", "content", "intent"])
    }

    func testRoundTripsAndValidates() throws {
        let envelope = CaptureEnvelope(draft: CaptureDraft(content: "x", intent: "y", sourceURL: URL(string: "https://a.b")))
        XCTAssertEqual(try CaptureEnvelope.decode(envelope.encoded()), envelope)
        XCTAssertEqual(envelope.fileName, "\(envelope.id).thatthingcapture")
    }

    func testDecodeAcceptsFractionalSecondsFromOtherWriters() throws {
        let json =
            #"{"version":1,"id":"6F1C2B8E-1D7A-4B57-9C55-3E0F5C2A9B10","createdAt":"2026-12-11T08:00:00.123Z","content":"hi","intent":""}"#
        XCTAssertNoThrow(try CaptureEnvelope.decode(Data(json.utf8)))
    }

    func testRejectsInvalidEnvelopes() {
        let base = CaptureEnvelope(id: UUID().uuidString, createdAt: "2026-12-11T08:00:00Z", content: "x", intent: "")
        var wrongVersion = base
        wrongVersion.version = 2
        XCTAssertThrowsError(try wrongVersion.validate()) { XCTAssertEqual($0 as? CaptureEnvelopeError, .unsupportedVersion(2)) }
        var badID = base
        badID.id = "nope"
        XCTAssertThrowsError(try badID.validate())
        var badDate = base
        badDate.createdAt = "yesterday"
        XCTAssertThrowsError(try badDate.validate())
        var empty = base
        empty.content = "  "
        XCTAssertThrowsError(try empty.validate()) { XCTAssertEqual($0 as? CaptureEnvelopeError, .empty) }
    }

    func testFingerprintIgnoresIntentTimeAndURLCosmetics() {
        let a = CaptureEnvelope(draft: CaptureDraft(content: "x", intent: "one", sourceURL: URL(string: "HTTPS://Example.com/a/")))
        let b = CaptureEnvelope(draft: CaptureDraft(content: " x\n", intent: "two", sourceURL: URL(string: "https://example.com/a")))
        let c = CaptureEnvelope(draft: CaptureDraft(content: "x", intent: "one", sourceURL: URL(string: "https://example.com/b")))
        XCTAssertEqual(a.fingerprint, b.fingerprint)
        XCTAssertNotEqual(a.fingerprint, c.fingerprint)
    }

    func testComposerDetectsLoneLinks() {
        let link = CaptureDraft.fromComposer(text: "  https://youtu.be/abc \n", intent: " later ")
        XCTAssertEqual(link.sourceURL?.absoluteString, "https://youtu.be/abc")
        XCTAssertEqual(link.content, "https://youtu.be/abc")
        XCTAssertEqual(link.intent, "later")
        XCTAssertNil(CaptureDraft.fromComposer(text: "read https://a.b soon", intent: "").sourceURL)
        XCTAssertNil(CaptureDraft.fromComposer(text: "file:///etc/hosts", intent: "").sourceURL)
        XCTAssertTrue(CaptureDraft.fromComposer(text: "   ", intent: "why").isEmpty)
    }

    func testSharedPayloadUsesURLAsContentWhenNoText() {
        let draft = CaptureDraft.fromShared(SharedPayload(url: URL(string: "https://a.b/c")), intent: "idea")
        XCTAssertEqual(draft.content, "https://a.b/c")
        XCTAssertEqual(draft.sourceURL?.absoluteString, "https://a.b/c")
        let titled = CaptureDraft.fromShared(SharedPayload(text: "Title", url: URL(string: "https://a.b/c")), intent: "")
        XCTAssertEqual(titled.content, "Title")
    }
}
