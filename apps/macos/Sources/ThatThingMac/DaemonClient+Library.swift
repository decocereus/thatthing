import Foundation

extension DaemonClient {
    /// Reads the capture's page again and returns the updated capture.
    func enrichCapture(id: String) async throws -> CaptureItemResponse {
        let item: CaptureItemResponse = try decode(
            await send("POST", "api/v1/captures/\(Self.pathSegment(id))/enrich", timeout: 90))
        await didMutate()
        return item
    }
}
