import XCTest

@testable import ThatThingMac

final class RemoteTunnelTests: XCTestCase {
    func testOnlyPublicHostnames() throws {
        XCTAssertEqual(try RemoteTunnel.validatedHost(" MCP.Example.com "), "mcp.example.com")
        for invalid in ["localhost", "127.0.0.1", "mcp.app:123", "https://mcp.app", "a.b/path", "a.b?token=x", "-app.com", "a..b"] {
            XCTAssertThrowsError(try RemoteTunnel.validatedHost(invalid))
        }
    }

    func testPrivateCredentialFilesLaunchAndRotation() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let service = RemoteTunnel(directory: root, resources: root, agents: root)
        XCTAssertThrowsError(try service.configure(hostname: "mcp.example.com", token: "wrong"))
        let sample = ["a": "test", "t": UUID().uuidString, "s": "test-secret"]
        let connector = try JSONSerialization.data(withJSONObject: sample).base64EncodedString()
        try service.configure(hostname: "mcp.example.com", token: connector)
        let first = try service.token()
        XCTAssertEqual(first.count, 72)
        for name in ["mcp.token", "connector.token", "hostname"] {
            let mode = try FileManager.default.attributesOfItem(atPath: root.appendingPathComponent(name).path)[.posixPermissions] as? Int
            XCTAssertEqual(mode, 0o600)
        }
        let plist = String(decoding: try service.jobData(), as: UTF8.self)
        XCTAssertFalse(plist.contains(first))
        XCTAssertFalse(plist.contains(connector))
        XCTAssertTrue(plist.contains("thing-tunnel"))
        try service.rotate()
        let config = try service.configuration()
        XCTAssertFalse(config.contains(first))
        XCTAssertFalse(config.contains("command"))
        XCTAssertTrue(config.contains("\"thatthing\""))
        XCTAssertTrue(config.contains("https://mcp.example.com/mcp"))
        XCTAssertTrue(try config.contains("Bearer " + service.token()))
        XCTAssertFalse(config.contains(connector))
    }

    func testRemoteClientNamesAndDetails() throws {
        XCTAssertEqual(RemoteClient.cleanName(" Zuko Bot "), "zuko-bot")
        for bad in ["", "default", "zuko/x", "zükö", String(repeating: "a", count: 65)] {
            XCTAssertNil(RemoteClient.cleanName(bad), bad)
        }
        let json = #"[{"name":"default","last_seen":"2020-05-16T09:00:00.123456Z"},{"name":"zuko","created_at":"2020-05-16T09:00:00Z"}]"#
        let clients = try JSONDecoder().decode([RemoteClient].self, from: Data(json.utf8))
        XCTAssertEqual(clients.map(\.title), ["Shared token", "zuko"])
        XCTAssertTrue(clients[0].detail.contains("2020"), clients[0].detail)
        XCTAssertEqual(clients[1].detail, "Not used yet")
    }
}
