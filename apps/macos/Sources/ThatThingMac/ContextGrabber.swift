import AppKit
import ApplicationServices
import Foundation
import UniformTypeIdentifiers

struct GrabbedContext {
    var url: String?
    var title: String?
    var text: String
    var sourceApp: String
    var clipboardImagePNG: Data?
    var selectedText: String?
    var targetPID: pid_t?
    var targetBundleID: String?

    static func image(_ png: Data, sourceApp: String) -> GrabbedContext {
        GrabbedContext(
            url: nil, title: nil, text: "", sourceApp: sourceApp,
            clipboardImagePNG: png
        )
    }

    static func text(_ raw: String, sourceApp: String) -> GrabbedContext {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return GrabbedContext(
            url: ContextGrabber.extractFirstURL(from: trimmed), title: nil, text: trimmed,
            sourceApp: sourceApp, clipboardImagePNG: nil
        )
    }
}

enum ContextGrabber {
    enum ScriptDialect: Equatable {
        case activeTabBrowser
        case currentTabBrowser
        case documentUrlBrowser
        case none
    }

    private enum TabScriptResult {
        case webPage(GrabbedContext)
        case nonWebActiveTab(rawURL: String)
        case noWindow
        case failed(errorNumber: Int?, message: String?)

        var browserAnswered: Bool {
            if case .failed = self { return false }
            return true
        }
    }

    private static var dialectCache: [String: ScriptDialect] = [:]
    private static let noWindowSentinel = "__THATTHING_NO_WINDOW__"

    static func capture(targetApp: NSRunningApplication?) -> GrabbedContext {
        let app = targetApp
        let appName = app?.localizedName ?? "macOS"

        if let app, let bundleId = app.bundleIdentifier {
            let dialect = detectScriptDialect(for: app, bundleId: bundleId)
            if let script = tabScript(for: dialect, bundleId: bundleId) {
                let result = runTabScript(script, appName: appName)
                if result.browserAnswered { PermissionPrompts().recordAutomationAllowed(bundleID: bundleId) }
                switch result {
                case .webPage(let ctx):
                    let enriched = withTarget(ctx, app: app)
                    logGrab(appName: appName, strategy: "applescript", context: enriched)
                    return enriched
                case .nonWebActiveTab:
                    let selection =
                        AXIsProcessTrusted()
                        ? focusedSelectedText(in: AXUIElementCreateApplication(app.processIdentifier))
                        : nil
                    let ctx = GrabbedContext(
                        url: nil,
                        title: nil,
                        text: selection ?? "",
                        sourceApp: appName,
                        selectedText: selection,
                        targetPID: app.processIdentifier,
                        targetBundleID: bundleId
                    )
                    logGrab(appName: appName, strategy: "applescript_non_web", context: ctx)
                    return ctx
                case .noWindow:
                    let ctx = emptyContext(appName: appName)
                    logGrab(appName: appName, strategy: "applescript_no_window", context: ctx)
                    return ctx
                case .failed(let errorNumber, let message):
                    Diagnostics.log(
                        "context_grab_applescript_failed", level: "warn",
                        fields: [
                            "app": appName,
                            "bundle_id": bundleId,
                            "error_number": errorNumber.map(String.init) ?? "",
                            "error_message": message ?? "",
                        ])
                    // Automation denied: remember it so the capture panel can explain it once.
                    if PermissionPrompts.isAutomationDenied(errorNumber: errorNumber) {
                        PermissionPrompts().recordAutomationDenial(appName: appName, bundleID: bundleId)
                    }
                }
            }
        }

        if let app, AXIsProcessTrusted(),
            let (axCtx, strategy) = captureViaAccessibility(app: app, appName: appName)
        {
            let enriched = withTarget(axCtx, app: app)
            logGrab(appName: appName, strategy: strategy, context: enriched)
            return enriched
        }

        let empty = emptyContext(appName: appName)
        logGrab(appName: appName, strategy: "none", context: empty)
        return empty
    }

    private static func emptyContext(appName: String) -> GrabbedContext {
        GrabbedContext(
            url: nil,
            title: nil,
            text: "",
            sourceApp: appName
        )
    }

    private static func logGrab(appName: String, strategy: String, context: GrabbedContext) {
        Diagnostics.log(
            "context_grab",
            fields: [
                "app": appName,
                "strategy": strategy,
                "has_url": context.url != nil ? "1" : "0",
                "has_selection": context.selectedText != nil ? "1" : "0",
                "host": Format.host(context.url) ?? "",
            ])
    }

    private static func tabScript(for dialect: ScriptDialect, bundleId: String) -> String? {
        let escapedBundleId = PageExtractor.appleScriptStringLiteral(bundleId)
        switch dialect {
        case .activeTabBrowser:
            return """
                tell application id \(escapedBundleId)
                    if (count of windows) = 0 then return "\(noWindowSentinel)"
                    set activeTab to active tab of front window
                    set u to ""
                    set t to ""
                    try
                        set rawU to URL of activeTab
                        if rawU is not missing value then set u to (rawU as text)
                    end try
                    try
                        set rawT to title of activeTab
                        if rawT is not missing value then set t to (rawT as text)
                    end try
                    return u & linefeed & t
                end tell
                """
        case .currentTabBrowser:
            return """
                tell application id \(escapedBundleId)
                    if (count of windows) = 0 then return "\(noWindowSentinel)"
                    set activeTab to current tab of front window
                    set u to ""
                    set t to ""
                    try
                        set rawU to URL of activeTab
                        if rawU is not missing value then set u to (rawU as text)
                    end try
                    try
                        set rawT to name of activeTab
                        if rawT is not missing value then set t to (rawT as text)
                    end try
                    return u & linefeed & t
                end tell
                """
        case .documentUrlBrowser:
            return """
                tell application id \(escapedBundleId)
                    if (count of documents) = 0 then return "\(noWindowSentinel)"
                    set u to ""
                    set t to ""
                    try
                        set rawU to URL of front document
                        if rawU is not missing value then set u to (rawU as text)
                    end try
                    try
                        set rawT to name of front document
                        if rawT is not missing value then set t to (rawT as text)
                    end try
                    return u & linefeed & t
                end tell
                """
        case .none:
            return nil
        }
    }

    private static func withTarget(_ context: GrabbedContext, app: NSRunningApplication) -> GrabbedContext {
        var context = context
        context.targetPID = app.processIdentifier
        context.targetBundleID = app.bundleIdentifier
        if context.selectedText == nil, AXIsProcessTrusted() {
            context.selectedText = focusedSelectedText(in: AXUIElementCreateApplication(app.processIdentifier))
        }
        return context
    }

    private static func focusedSelectedText(in axApp: AXUIElement) -> String? {
        AXUIElementSetMessagingTimeout(axApp, 0.20)
        guard let focused = axElementAttr(axApp, kAXFocusedUIElementAttribute),
            axStringAttr(focused, kAXSubroleAttribute) != "AXSecureTextField"
        else { return nil }
        if let selection = PageExtractor.nonEmpty(axStringAttr(focused, kAXSelectedTextAttribute)) {
            return selection
        }
        // Browser selections often belong to the page rather than the focused paragraph.
        var node: AXUIElement? = focused
        let deadline = ProcessInfo.processInfo.systemUptime + 0.25
        for _ in 0..<30 {
            guard let element = node, ProcessInfo.processInfo.systemUptime < deadline else { break }
            if axStringAttr(element, kAXRoleAttribute) == "AXWebArea", let selection = webSelection(element) {
                return selection
            }
            node = axElementAttr(element, kAXParentAttribute)
        }
        return nil
    }

    private static func webSelection(_ element: AXUIElement) -> String? {
        if let text = PageExtractor.nonEmpty(axStringAttr(element, kAXSelectedTextAttribute)) { return text }
        var range: CFTypeRef?
        var text: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, "AXSelectedTextMarkerRange" as CFString, &range) == .success,
            let range,
            AXUIElementCopyParameterizedAttributeValue(element, "AXStringForTextMarkerRange" as CFString, range, &text) == .success
        else { return nil }
        return PageExtractor.nonEmpty(text as? String)
    }

    static func visiblePageSelection(pid: pid_t, url: String) -> String? {
        guard AXIsProcessTrusted() else { return nil }
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, 0.15)
        enableManualAccessibilityIfSupported(app)
        guard let window = axElementAttr(app, kAXFocusedWindowAttribute),
            let hit = findActiveWebURLInWindow(window, windowTitle: axStringAttr(window, kAXTitleAttribute)),
            let area = hit.area, PageExtractor.samePageURL(hit.url, url)
        else { return nil }
        return webSelection(area)
    }

    /// PNG bytes for an image on the general pasteboard, or nil.
    /// A copied file only counts when the file itself is an image, because Finder also
    /// puts the file's icon on the pasteboard as TIFF.
    static func clipboardImagePNG() -> Data? {
        let pasteboard = NSPasteboard.general
        if let files = pasteboard.readObjects(
            forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]
        ) as? [URL], let first = files.first {
            return imagePNG(fromFile: first)
        }
        if let png = pasteboard.data(forType: .png) {
            return png
        }
        if let tiff = pasteboard.data(forType: .tiff), let image = NSImage(data: tiff) {
            return pngData(from: image)
        }
        if let image = pasteboard.readObjects(forClasses: [NSImage.self])?.first as? NSImage {
            return pngData(from: image)
        }
        return nil
    }

    static func imagePNG(fromFile url: URL) -> Data? {
        guard let type = UTType(filenameExtension: url.pathExtension), type.conforms(to: .image),
            let data = try? Data(contentsOf: url)
        else { return nil }
        if type == .png { return data }
        return NSImage(data: data).flatMap(pngData(from:))
    }

    static func pngData(from image: NSImage) -> Data? {
        guard let tiff = image.tiffRepresentation, let rep = NSBitmapImageRep(data: tiff) else { return nil }
        return rep.representation(using: .png, properties: [:])
    }

    static func requestAccessibilityPermission() {
        let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        _ = AXIsProcessTrustedWithOptions(opts)
    }

    private static func detectScriptDialect(for app: NSRunningApplication, bundleId: String) -> ScriptDialect {
        if let cached = dialectCache[bundleId] {
            return cached
        }
        let dialect = inspectSdef(app: app)
        dialectCache[bundleId] = dialect
        return dialect
    }

    static func scriptingDefinitionXML(bundleURL: URL) -> String? {
        guard let bundle = Bundle(url: bundleURL),
            let sdefName = bundle.object(forInfoDictionaryKey: "OSAScriptingDefinition") as? String
        else { return nil }

        let resourcesDir = bundleURL.appendingPathComponent("Contents/Resources")
        var sdefURL = resourcesDir.appendingPathComponent(sdefName)
        if !FileManager.default.fileExists(atPath: sdefURL.path),
            !sdefName.hasSuffix(".sdef")
        {
            sdefURL = resourcesDir.appendingPathComponent("\(sdefName).sdef")
        }
        return try? String(contentsOf: sdefURL, encoding: .utf8)
    }

    private static func inspectSdef(app: NSRunningApplication) -> ScriptDialect {
        guard let bundleURL = app.bundleURL, let xml = scriptingDefinitionXML(bundleURL: bundleURL) else {
            return .none
        }
        return parseScriptDialect(sdefXML: xml)
    }

    static func parseScriptDialect(sdefXML xml: String) -> ScriptDialect {
        if xml.contains("name=\"active tab\"") && xml.contains("name=\"URL\"") {
            return .activeTabBrowser
        }

        if xml.contains("name=\"current tab\"") && xml.contains("name=\"URL\"") {
            return .currentTabBrowser
        }

        if (xml.contains("name=\"document\"") || xml.contains("extends=\"document\""))
            && xml.contains("name=\"URL\"")
            && xml.contains("code=\"pURL\"")
        {
            return .documentUrlBrowser
        }

        return .none
    }

    private static func runTabScript(_ source: String, appName: String) -> TabScriptResult {
        var error: NSDictionary?
        guard let script = NSAppleScript(source: source) else {
            return .failed(errorNumber: nil, message: "could not compile AppleScript")
        }
        let descriptor = script.executeAndReturnError(&error)
        if let error {
            let number = (error[NSAppleScript.errorNumber] as? NSNumber)?.intValue
            let message =
                error[NSAppleScript.errorBriefMessage] as? String
                ?? error[NSAppleScript.errorMessage] as? String
            return .failed(errorNumber: number, message: message)
        }
        guard let output = descriptor.stringValue else {
            return .failed(errorNumber: nil, message: "empty AppleScript result")
        }
        if output == noWindowSentinel {
            return .noWindow
        }

        let lines = output.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false)
        let url = lines.first.map(String.init)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let rawTitle = lines.count > 1 ? String(lines[1]) : nil
        let title = PageExtractor.nonEmpty(rawTitle)

        guard let normalized = PageExtractor.normalizedWebURL(url) else {
            return .nonWebActiveTab(rawURL: url)
        }
        return .webPage(
            GrabbedContext(
                url: normalized,
                title: title,
                text: normalized,
                sourceApp: appName
            ))
    }

    private struct WebAreaHit {
        var url: String
        var title: String?
        var strategy: String
        var area: AXUIElement?
    }

    private static func captureViaAccessibility(
        app: NSRunningApplication, appName: String
    ) -> (context: GrabbedContext, strategy: String)? {
        let axApp = AXUIElementCreateApplication(app.processIdentifier)
        AXUIElementSetMessagingTimeout(axApp, 0.25)

        let windowTitle: String?
        var windowDocURL: String?
        let frontWindow =
            axElementAttr(axApp, kAXFocusedWindowAttribute)
            ?? axElementAttr(axApp, kAXMainWindowAttribute)

        if let win = frontWindow {
            windowTitle = PageExtractor.nonEmpty(axStringAttr(win, kAXTitleAttribute))
            if let doc = axStringAttr(win, kAXDocumentAttribute), !doc.isEmpty {
                windowDocURL = doc
            }
        } else {
            windowTitle = nil
        }

        let focused = axElementAttr(axApp, kAXFocusedUIElementAttribute)
        var selectedText: String?
        if let focused,
            let sel = axStringAttr(focused, kAXSelectedTextAttribute)?
                .trimmingCharacters(in: .whitespacesAndNewlines),
            !sel.isEmpty
        {
            selectedText = sel
        }

        var webHit: WebAreaHit?
        var focusedIsNonWeb = false
        if let docURL = windowDocURL.flatMap(PageExtractor.normalizedWebURL) {
            webHit = WebAreaHit(url: docURL, title: windowTitle, strategy: "accessibility_document")
        }
        if webHit == nil, let focused {
            switch focusedWebAreaLookup(from: focused, fallbackTitle: windowTitle) {
            case .webPage(let hit): webHit = hit
            case .nonWebPage: focusedIsNonWeb = true
            case .none: break
            }
        }
        if webHit == nil, !focusedIsNonWeb, let win = frontWindow {
            webHit = findActiveWebURLInWindow(win, windowTitle: windowTitle)
        }
        if webHit == nil, !focusedIsNonWeb {
            enableManualAccessibilityIfSupported(axApp)
        }

        if let sel = selectedText {
            let url = webHit?.url ?? extractFirstURL(from: sel)
            let context = GrabbedContext(
                url: url,
                title: webHit?.title ?? windowTitle,
                text: url ?? sel,
                sourceApp: appName,
                selectedText: sel
            )
            return (context, webHit?.strategy ?? "accessibility_selection")
        }

        if let hit = webHit {
            let context = GrabbedContext(
                url: hit.url,
                title: hit.title ?? windowTitle,
                text: hit.url,
                sourceApp: appName
            )
            return (context, hit.strategy)
        }

        return nil
    }

    private enum FocusedWebAreaResult {
        case webPage(WebAreaHit)
        case nonWebPage
        case none
    }

    private static func focusedWebAreaLookup(from focused: AXUIElement, fallbackTitle: String?) -> FocusedWebAreaResult {
        var current: AXUIElement? = focused
        var outermostWebArea: AXUIElement?
        var hops = 0
        while let el = current, hops < 40 {
            hops += 1
            if axStringAttr(el, kAXRoleAttribute) == "AXWebArea" {
                outermostWebArea = el
            }
            let next = axElementAttr(el, kAXParentAttribute)
            if let next, CFEqual(next, el) { break }
            current = next
        }
        guard let webArea = outermostWebArea,
            let rawURL = axStringAttr(webArea, "AXURL")?.trimmingCharacters(in: .whitespacesAndNewlines),
            !rawURL.isEmpty
        else { return .none }
        guard let url = PageExtractor.normalizedWebURL(rawURL) else {
            return .nonWebPage
        }
        let title = PageExtractor.nonEmpty(axStringAttr(webArea, kAXTitleAttribute)) ?? fallbackTitle
        return .webPage(WebAreaHit(url: url, title: title, strategy: "accessibility_focused_webarea"))
    }

    private static let skippedAXRoles: Set<String> = [
        "AXMenuBar", "AXMenu", "AXMenuItem", "AXScrollBar", "AXTabGroup", "AXSheet", "AXDrawer",
    ]

    private static func findActiveWebURLInWindow(_ window: AXUIElement, windowTitle: String?) -> WebAreaHit? {
        let windowFrame = axFrame(window)
        var queue: [(element: AXUIElement, depth: Int, inToolbar: Bool)] = [(window, 0, false)]
        var index = 0
        var budget = 500

        var bestArea: (score: CGFloat, url: String, title: String?, element: AXUIElement)?
        var addressBarURL: String?

        let deadline = ProcessInfo.processInfo.systemUptime + 0.45
        while index < queue.count, budget > 0, ProcessInfo.processInfo.systemUptime < deadline {
            let (element, depth, inToolbar) = queue[index]
            index += 1
            budget -= 1

            let role = axStringAttr(element, kAXRoleAttribute) ?? ""
            if skippedAXRoles.contains(role) { continue }

            if role == "AXWebArea" {
                if let rawURL = axStringAttr(element, "AXURL"),
                    let norm = PageExtractor.normalizedWebURL(rawURL)
                {
                    let frame = axFrame(element)
                    if let visibleArea = visibleAreaScore(elementFrame: frame, windowFrame: windowFrame) {
                        let areaTitle = PageExtractor.nonEmpty(axStringAttr(element, kAXTitleAttribute))
                        let titleBonus: CGFloat = (windowTitle != nil && areaTitle == windowTitle) ? 1.0 : 0.0
                        let score = visibleArea + titleBonus
                        if score > (bestArea?.score ?? -1) {
                            bestArea = (score, norm, areaTitle ?? windowTitle, element)
                        }
                    }
                }
                // Do not descend into AXWebArea: nested AXWebAreas are iframes, and text fields inside
                // a page are form inputs rather than browser address bars.
                continue
            }

            if addressBarURL == nil,
                role == kAXTextFieldRole || role == kAXComboBoxRole,
                isLikelyAddressBar(element, inToolbar: inToolbar),
                let val = axStringAttr(element, kAXValueAttribute),
                let norm = normalizeAddressBarURL(val)
            {
                addressBarURL = norm
            }

            guard depth < 16 else { continue }
            var childrenRef: CFTypeRef?
            let err = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenRef)
            guard err == .success, let children = childrenRef as? [AXUIElement] else { continue }
            let childInToolbar = inToolbar || role == "AXToolbar"
            for child in children {
                queue.append((child, depth + 1, childInToolbar))
            }
        }

        if let bestArea {
            return WebAreaHit(url: bestArea.url, title: bestArea.title, strategy: "accessibility_largest_webarea", area: bestArea.element)
        }
        if let addressBarURL {
            return WebAreaHit(url: addressBarURL, title: windowTitle, strategy: "accessibility_address_bar")
        }
        return nil
    }

    static func visibleAreaScore(elementFrame: CGRect?, windowFrame: CGRect?) -> CGFloat? {
        guard let frame = elementFrame else { return nil }
        guard frame.width >= 100, frame.height >= 100 else { return nil }
        if let windowFrame, windowFrame.width > 0, windowFrame.height > 0 {
            let visible = frame.intersection(windowFrame)
            guard !visible.isNull, visible.width >= 100, visible.height >= 100 else { return nil }
            return visible.width * visible.height
        }
        return frame.width * frame.height
    }

    private static func isLikelyAddressBar(_ element: AXUIElement, inToolbar: Bool) -> Bool {
        if inToolbar { return true }
        let hints = [
            axStringAttr(element, "AXIdentifier"),
            axStringAttr(element, kAXDescriptionAttribute),
            axStringAttr(element, kAXRoleDescriptionAttribute),
            axStringAttr(element, kAXTitleAttribute),
        ].compactMap { $0?.lowercased() }
        return hints.contains { hint in
            hint.contains("address") || hint.contains("location") || hint.contains("omnibox")
                || hint.contains("url") || hint.contains("website")
        }
    }

    static func normalizeAddressBarURL(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains(where: \.isWhitespace) else { return nil }
        if let direct = PageExtractor.normalizedWebURL(trimmed),
            let host = URLComponents(string: direct)?.host, !host.isEmpty
        {
            return direct
        }
        if trimmed.range(of: #"^[A-Za-z][A-Za-z0-9+.-]*:"#, options: .regularExpression) != nil {
            return nil
        }
        let candidate = "https://\(trimmed)"
        guard let comps = URLComponents(string: candidate),
            let host = comps.host?.lowercased(),
            host.contains("."),
            !host.hasPrefix("."), !host.hasSuffix(".")
        else { return nil }
        let labels = host.split(separator: ".")
        guard labels.count >= 2,
            let tld = labels.last, tld.count >= 2, tld.allSatisfy(\.isLetter)
        else { return nil }
        return candidate
    }

    private static func enableManualAccessibilityIfSupported(_ axApp: AXUIElement) {
        let attr = "AXManualAccessibility" as CFString
        var current: CFTypeRef?
        if AXUIElementCopyAttributeValue(axApp, attr, &current) == .success,
            (current as? Bool) == false
        {
            _ = AXUIElementSetAttributeValue(axApp, attr, kCFBooleanTrue)
        }
    }

    private static func axFrame(_ element: AXUIElement) -> CGRect? {
        var posRef: CFTypeRef?
        var sizeRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, kAXPositionAttribute as CFString, &posRef) == .success,
            AXUIElementCopyAttributeValue(element, kAXSizeAttribute as CFString, &sizeRef) == .success,
            let posRef, let sizeRef,
            CFGetTypeID(posRef) == AXValueGetTypeID(),
            CFGetTypeID(sizeRef) == AXValueGetTypeID()
        else { return nil }
        var pos = CGPoint.zero
        var size = CGSize.zero
        guard AXValueGetValue(posRef as! AXValue, .cgPoint, &pos),
            AXValueGetValue(sizeRef as! AXValue, .cgSize, &size)
        else { return nil }
        return CGRect(origin: pos, size: size)
    }

    private static func axElementAttr(_ element: AXUIElement, _ attr: String) -> AXUIElement? {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attr as CFString, &ref) == .success,
            let ref,
            CFGetTypeID(ref) == AXUIElementGetTypeID()
        else { return nil }
        return (ref as! AXUIElement)
    }

    private static func axStringAttr(_ element: AXUIElement, _ attr: String) -> String? {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attr as CFString, &ref) == .success,
            let ref
        else { return nil }
        if let str = ref as? String { return str }
        if let url = ref as? URL { return url.absoluteString }
        if let nsurl = ref as? NSURL { return nsurl.absoluteString }
        return nil
    }

    static func extractFirstURL(from text: String) -> String? {
        for token in text.components(separatedBy: .whitespacesAndNewlines) {
            if token.hasPrefix("http://") || token.hasPrefix("https://"),
                URL(string: token) != nil
            {
                return token
            }
        }
        return nil
    }
}
