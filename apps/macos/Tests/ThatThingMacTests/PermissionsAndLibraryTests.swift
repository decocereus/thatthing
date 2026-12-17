import XCTest

@testable import ThatThingMac

private final class EnrichURLProtocol: URLProtocol {
    static let lock = NSLock()
    static var requests: [URLRequest] = []
    static var status = 200
    static var body = Data()

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        Self.lock.lock()
        Self.requests.append(request)
        let status = Self.status
        let body = Self.body
        Self.lock.unlock()
        let response = HTTPURLResponse(
            url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

final class PermissionsAndLibraryTests: XCTestCase {
    private var suiteName = ""
    private var defaults: UserDefaults!

    override func setUp() {
        super.setUp()
        suiteName = "PermissionsAndLibraryTests-\(UUID().uuidString)"
        defaults = UserDefaults(suiteName: suiteName)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suiteName)
        defaults = nil
        EnrichURLProtocol.lock.lock()
        EnrichURLProtocol.requests = []
        EnrichURLProtocol.status = 200
        EnrichURLProtocol.body = Data()
        EnrichURLProtocol.lock.unlock()
        super.tearDown()
    }

    // MARK: Add why

    private func hit(_ json: String) throws -> SearchHit {
        try JSONDecoder().decode(SearchHit.self, from: Data(json.utf8))
    }

    func testNeedsWhyOnlyForCurrentSavesWithoutAReason() throws {
        XCTAssertTrue(CaptureFollowUp.needsWhy(try hit(#"{"id":"a","title":"A"}"#)))
        XCTAssertTrue(CaptureFollowUp.needsWhy(try hit(#"{"id":"a","intent":"   \n"}"#)))
        XCTAssertFalse(CaptureFollowUp.needsWhy(try hit(#"{"id":"a","intent":"For the proposal"}"#)))
        XCTAssertFalse(CaptureFollowUp.needsWhy(try hit(#"{"id":"a","superseded":true}"#)))
    }

    // MARK: Not processed

    private func frontmatter(_ json: String) throws -> CaptureFrontmatter {
        try JSONDecoder().decode(CaptureFrontmatter.self, from: Data(json.utf8))
    }

    func testNotProcessedNeedsASourceURLAndAMissingOrFailedRead() throws {
        let url = #""source_url":"https://example.com/a""#
        XCTAssertTrue(CaptureFollowUp.notProcessed(try frontmatter("{\(url)}")))
        XCTAssertTrue(CaptureFollowUp.notProcessed(try frontmatter(#"{\#(url),"enrichment_status":"failed"}"#)))
        XCTAssertTrue(CaptureFollowUp.notProcessed(try frontmatter(#"{\#(url),"enrichment_status":"  "}"#)))
        XCTAssertFalse(CaptureFollowUp.notProcessed(try frontmatter(#"{\#(url),"enrichment_status":"pending"}"#)))
        XCTAssertFalse(CaptureFollowUp.notProcessed(try frontmatter(#"{\#(url),"enrichment_status":"done"}"#)))
        XCTAssertFalse(CaptureFollowUp.notProcessed(try frontmatter(#"{"type":"note","enrichment_status":"failed"}"#)))
    }

    @MainActor
    func testEnrichCapturePostsToTheEnrichRoute() async throws {
        EnrichURLProtocol.lock.lock()
        EnrichURLProtocol.body = Data(
            #"{"frontmatter":{"id":"01ABC","source_url":"https://example.com","enrichment_status":"done"}}"#.utf8)
        EnrichURLProtocol.lock.unlock()
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [EnrichURLProtocol.self]
        let client = DaemonClient(baseURLString: "http://127.0.0.1:9", session: URLSession(configuration: config))

        let item = try await client.enrichCapture(id: "01ABC")

        XCTAssertEqual(item.frontmatter.enrichmentStatus, "done")
        XCTAssertFalse(CaptureFollowUp.notProcessed(item.frontmatter))
        EnrichURLProtocol.lock.lock()
        let enrich = EnrichURLProtocol.requests.first { $0.url?.path.hasSuffix("/enrich") == true }
        EnrichURLProtocol.lock.unlock()
        XCTAssertEqual(enrich?.httpMethod, "POST")
        XCTAssertEqual(enrich?.url?.absoluteString, "http://127.0.0.1:9/api/v1/captures/01ABC/enrich")
    }

    // MARK: One-time prompts

    func testAccessibilityPromptIsClaimedOnceAndOnlyWhenNeeded() {
        let prompts = PermissionPrompts(defaults: defaults)
        XCTAssertFalse(prompts.claimAccessibilityPrompt(trusted: true, attachContext: true))
        XCTAssertFalse(prompts.claimAccessibilityPrompt(trusted: false, attachContext: false))
        XCTAssertTrue(prompts.claimAccessibilityPrompt(trusted: false, attachContext: true))
        XCTAssertFalse(prompts.claimAccessibilityPrompt(trusted: false, attachContext: true))
        XCTAssertFalse(PermissionPrompts(defaults: defaults).claimAccessibilityPrompt(trusted: false, attachContext: true))
    }

    func testScreenRecordingPromptIsClaimedOnce() {
        let prompts = PermissionPrompts(defaults: defaults)
        XCTAssertFalse(prompts.claimScreenRecordingPrompt(granted: true))
        XCTAssertTrue(prompts.claimScreenRecordingPrompt(granted: false))
        XCTAssertFalse(prompts.claimScreenRecordingPrompt(granted: false))
    }

    // MARK: Automation

    func testOnlyErrAEEventNotPermittedCountsAsAutomationDenied() {
        XCTAssertTrue(PermissionPrompts.isAutomationDenied(errorNumber: -1743))
        XCTAssertFalse(PermissionPrompts.isAutomationDenied(errorNumber: -1728))
        XCTAssertFalse(PermissionPrompts.isAutomationDenied(errorNumber: -600))
        XCTAssertFalse(PermissionPrompts.isAutomationDenied(errorNumber: nil))
    }

    func testAutomationDenialIsExplainedOncePerBrowserAndClearedWhenAllowed() {
        let prompts = PermissionPrompts(defaults: defaults)
        XCTAssertNil(prompts.claimAutomationNotice())

        prompts.recordAutomationDenial(appName: "Google Chrome", bundleID: "com.google.Chrome", at: Date(timeIntervalSince1970: 100))
        XCTAssertEqual(prompts.lastAutomationDenial?.appName, "Google Chrome")
        let notice = prompts.claimAutomationNotice()
        XCTAssertEqual(
            notice?.notice, "Allow That Thing to read Google Chrome's tab in System Settings > Privacy & Security > Automation.")
        XCTAssertNil(prompts.claimAutomationNotice(), "the same browser is explained once")

        prompts.recordAutomationDenial(appName: "Google Chrome", bundleID: "com.google.Chrome")
        XCTAssertNil(prompts.claimAutomationNotice(), "a repeat denial does not explain again")

        prompts.recordAutomationDenial(appName: "Safari", bundleID: "com.apple.Safari")
        XCTAssertEqual(prompts.claimAutomationNotice()?.appName, "Safari")

        prompts.recordAutomationAllowed(bundleID: "com.google.Chrome")
        XCTAssertEqual(prompts.lastAutomationDenial?.bundleID, "com.apple.Safari", "allowing another browser keeps this denial")
        prompts.recordAutomationAllowed(bundleID: "com.apple.Safari")
        XCTAssertNil(prompts.lastAutomationDenial)

        prompts.recordAutomationDenial(appName: "Safari", bundleID: "com.apple.Safari")
        XCTAssertEqual(prompts.claimAutomationNotice()?.appName, "Safari", "after allowing and denying again, explain again")
    }

    func testPermissionSettingsLinksOpenTheRightPrivacyList() {
        XCTAssertEqual(
            AppPermission.accessibility.settingsURL?.absoluteString,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        XCTAssertEqual(
            AppPermission.screenRecording.settingsURL?.absoluteString,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        XCTAssertEqual(
            AppPermission.automation.settingsURL?.absoluteString,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation")
        XCTAssertNil(AppPermission.automation.isGranted)
    }
}
