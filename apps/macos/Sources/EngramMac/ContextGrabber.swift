import AppKit
import ApplicationServices
import Foundation
import UniformTypeIdentifiers

struct GrabbedContext {
    var url: String?
    var title: String?
    var text: String
    var sourceApp: String
    /// PNG bytes when the capture is an image (a dropped image or screenshot).
    var clipboardImagePNG: Data?
    /// Text highlighted in the target app, kept apart from `text`.
    var selectedText: String?
    /// The app the context came from, for background page extraction. Nil for drops.
    var targetPID: pid_t?
    var targetBundleID: String?

    static func image(_ png: Data, sourceApp: String) -> GrabbedContext {
        GrabbedContext(
            url: nil, title: nil, text: "", sourceApp: sourceApp,
            clipboardImagePNG: png
        )
    }

    /// Builds a context from free text, pulling out the first web URL if there is one.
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
    }

    private static var dialectCache: [String: ScriptDialect] = [:]
    private static let noWindowSentinel = "__ENGRAM_NO_WINDOW__"

    /// Universally capture context from ANY frontmost macOS app with zero hardcoded app lists:
    /// 1. Dynamic `.sdef` inspection (handles Chromium/Dew/Helium/Ardia/Arc/Safari/Orion/etc.)
    /// 2. Accessibility (`AXUIElement`) inspection (handles Firefox/Zen `AXWebArea`/`AXURL`,
    ///    selected text in Slack/Notion/Obsidian/PDFs, and `AXDocument` file/web URLs)
    /// Never silently grabs stale clipboard contents; users can paste links or images with ⌘V.
    static func capture(targetApp: NSRunningApplication?) -> GrabbedContext {
        let app = targetApp
        let appName = app?.localizedName ?? "macOS"

        // 1. Dynamic AppleScript dictionary (.sdef) detection — works for any scriptable browser
        if let app, let bundleId = app.bundleIdentifier {
            let dialect = detectScriptDialect(for: app, bundleId: bundleId)
            if let script = tabScript(for: dialect, bundleId: bundleId) {
                switch runTabScript(script, appName: appName) {
                case .webPage(let ctx):
                    let enriched = withTarget(ctx, app: app)
                    logGrab(appName: appName, strategy: "applescript", context: enriched)
                    return enriched
                case .nonWebActiveTab:
                    // The browser authoritatively told us the active tab is not a web page
                    // (e.g. new tab, settings, internal URL). Only keep highlighted text,
                    // never scrape another background tab from the Accessibility tree.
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
                }
            }
        }

        // 2. Universal Accessibility (AXUIElement) extraction for non-scriptable browsers & native/Electron apps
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

    /// Adds the target app and, when Accessibility is granted, the highlighted text.
    /// The `.sdef` path only reads the URL and title, so the highlight comes from one AX call.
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
        AXUIElementSetMessagingTimeout(axApp, 0.25)
        guard let focused = axElementAttr(axApp, kAXFocusedUIElementAttribute),
            let selection = axStringAttr(focused, kAXSelectedTextAttribute)?
                .trimmingCharacters(in: .whitespacesAndNewlines),
            !selection.isEmpty
        else { return nil }
        return selection
    }

    // MARK: - Clipboard Images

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

    // MARK: - Dynamic .sdef Inspection

    private static func detectScriptDialect(for app: NSRunningApplication, bundleId: String) -> ScriptDialect {
        if let cached = dialectCache[bundleId] {
            return cached
        }
        let dialect = inspectSdef(app: app)
        dialectCache[bundleId] = dialect
        return dialect
    }

    /// The app's AppleScript dictionary (`.sdef`) XML, or nil when it isn't scriptable.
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
        // Chromium / Dew / Helium / Ardia / Arc / Brave / Edge / etc.
        if xml.contains("name=\"active tab\"") && xml.contains("name=\"URL\"") {
            return .activeTabBrowser
        }

        // Safari / Orion / WebKit browsers exposing `current tab` on `window`
        if xml.contains("name=\"current tab\"") && xml.contains("name=\"URL\"") {
            return .currentTabBrowser
        }

        // Fallback WebKit browsers exposing `URL` (`pURL`) on `document`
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

    // MARK: - Universal Accessibility (AXUIElement) Extraction

    private struct WebAreaHit {
        var url: String
        var title: String?
        var strategy: String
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

        // 1. Check currently selected text in focused element (works in Slack, Notion, Obsidian, PDFs, browsers, editors)
        let focused = axElementAttr(axApp, kAXFocusedUIElementAttribute)
        var selectedText: String?
        if let focused,
            let sel = axStringAttr(focused, kAXSelectedTextAttribute)?
                .trimmingCharacters(in: .whitespacesAndNewlines),
            !sel.isEmpty
        {
            selectedText = sel
        }

        // 2. Find active web URL in strict priority order so inactive/background tabs never win:
        //    (a) AXDocument web URL
        //    (b) Outermost AXWebArea ancestor of the focused element (exact active tab/pane)
        //    (c) Largest visible on-screen AXWebArea in frontWindow (BFS skipping chrome)
        //    (d) Explicit browser address bar (never arbitrary form inputs inside pages)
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

        // Prefer selected text + URL if both exist (e.g. highlighted quote in Firefox/Zen or Notion/Slack)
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

    /// Walks up from the focused AX element to its outermost `AXWebArea` (avoiding nested iframes).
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

    /// Breadth-first scan of the front window for the largest visible top-level `AXWebArea` (never
    /// returning hidden/zero-size background tabs), falling back to an explicit browser address bar.
    private static func findActiveWebURLInWindow(_ window: AXUIElement, windowTitle: String?) -> WebAreaHit? {
        let windowFrame = axFrame(window)
        var queue: [(element: AXUIElement, depth: Int, inToolbar: Bool)] = [(window, 0, false)]
        var index = 0
        var budget = 500

        var bestArea: (score: CGFloat, url: String, title: String?)?
        var addressBarURL: String?

        while index < queue.count, budget > 0 {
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
                            bestArea = (score, norm, areaTitle ?? windowTitle)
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
            return WebAreaHit(url: bestArea.url, title: bestArea.title, strategy: "accessibility_largest_webarea")
        }
        if let addressBarURL {
            return WebAreaHit(url: addressBarURL, title: windowTitle, strategy: "accessibility_address_bar")
        }
        return nil
    }

    /// Returns a positive area score when an `AXWebArea` is plausibly visible on screen inside the window.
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

    /// Normalizes a value read from an explicit browser address bar (supporting both `https://...`
    /// and scheme-less display strings like `youtube.com/watch?v=...`, while rejecting search text
    /// and internal browser schemes).
    static func normalizeAddressBarURL(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains(where: \.isWhitespace) else { return nil }
        if let direct = PageExtractor.normalizedWebURL(trimmed),
            let host = URLComponents(string: direct)?.host, !host.isEmpty
        {
            return direct
        }
        // Reject explicit non-http(s) schemes (about:, chrome:, dew:, file:, javascript:, etc.).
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
