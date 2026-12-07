import AppKit
import ApplicationServices
import Foundation
import UniformTypeIdentifiers

struct GrabbedContext {
    var url: String?
    var title: String?
    var text: String
    var sourceApp: String
    var fromClipboard: Bool
    /// PNG bytes when the capture is an image: a clipboard screenshot or a dropped file.
    var clipboardImagePNG: Data?
    /// Text highlighted in the target app, kept apart from `text`.
    var selectedText: String?
    /// The app the context came from, for background page extraction. Nil for clipboard and drops.
    var targetPID: pid_t?
    var targetBundleID: String?

    static let clipboardImageSource = "Clipboard Image"

    static func image(_ png: Data, sourceApp: String = clipboardImageSource, fromClipboard: Bool = true) -> GrabbedContext {
        GrabbedContext(
            url: nil, title: nil, text: "", sourceApp: sourceApp,
            fromClipboard: fromClipboard, clipboardImagePNG: png
        )
    }

    /// Builds a context from free text, pulling out the first web URL if there is one.
    static func text(_ raw: String, sourceApp: String, fromClipboard: Bool = false) -> GrabbedContext {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return GrabbedContext(
            url: ContextGrabber.extractFirstURL(from: trimmed), title: nil, text: trimmed,
            sourceApp: sourceApp, fromClipboard: fromClipboard, clipboardImagePNG: nil
        )
    }
}

enum ContextGrabber {
    private enum ScriptDialect {
        case activeTabBrowser
        case documentUrlBrowser
        case none
    }

    private static var dialectCache: [String: ScriptDialect] = [:]

    /// Universally capture context from ANY frontmost macOS app with zero hardcoded app lists:
    /// 1. Dynamic `.sdef` inspection (handles Chromium/Dew/Helium/Ardia/Arc/Safari/Orion/etc.)
    /// 2. Accessibility (`AXUIElement`) inspection (handles Firefox/Zen `AXWebArea`/`AXURL`,
    ///    selected text in Slack/Notion/Obsidian/PDFs, and `AXDocument` file/web URLs)
    /// 3. Clipboard image (a CleanShot or macOS screenshot), when no URL or selection was found
    /// 4. Clipboard text fallback (clearly labeled as Clipboard)
    static func capture(targetApp: NSRunningApplication?) -> GrabbedContext {
        let app = targetApp ?? NSWorkspace.shared.frontmostApplication
        let appName = app?.localizedName ?? "macOS"

        // 1. Dynamic AppleScript dictionary (.sdef) detection — works for any scriptable browser
        if let app, let bundleId = app.bundleIdentifier {
            switch detectScriptDialect(for: app, bundleId: bundleId) {
            case .activeTabBrowser:
                let script = """
                tell application id "\(bundleId)"
                    if (count of windows) > 0 then
                        set u to URL of active tab of front window
                        set t to title of active tab of front window
                        return u & linefeed & t
                    end if
                end tell
                """
                if let ctx = runTabScript(script, appName: appName) {
                    return withTarget(ctx, app: app)
                }
            case .documentUrlBrowser:
                let script = """
                tell application id "\(bundleId)"
                    if (count of documents) > 0 then
                        set u to URL of front document
                        set t to name of front document
                        return u & linefeed & t
                    end if
                end tell
                """
                if let ctx = runTabScript(script, appName: appName) {
                    return withTarget(ctx, app: app)
                }
            case .none:
                break
            }
        }

        // 2. Universal Accessibility (AXUIElement) extraction for non-scriptable browsers & native/Electron apps
        var documentOnly: GrabbedContext?
        if let app, AXIsProcessTrusted(),
           let (axCtx, isDocumentOnly) = captureViaAccessibility(app: app, appName: appName)
        {
            if !isDocumentOnly { return withTarget(axCtx, app: app) }
            documentOnly = withTarget(axCtx, app: app)
        }

        // 3. A clipboard image beats a bare document path and clipboard text
        if let png = clipboardImagePNG() {
            return .image(png)
        }
        if let documentOnly {
            return documentOnly
        }

        // 4. Fallback to clipboard text (clearly labeled so user always knows its origin)
        let clip = NSPasteboard.general.string(forType: .string)?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let clipUrl = extractFirstURL(from: clip)
        return GrabbedContext(
            url: clipUrl,
            title: nil,
            text: clip,
            sourceApp: clip.isEmpty ? appName : "Clipboard",
            fromClipboard: !clip.isEmpty
        )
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

    static var hasAccessibilityPermission: Bool {
        AXIsProcessTrusted()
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

        // Chromium / Dew / Helium / Ardia / Arc / Brave / Edge / etc.
        if xml.contains("name=\"active tab\"") && xml.contains("name=\"URL\"") {
            return .activeTabBrowser
        }

        // Safari / Orion / WebKit browsers exposing `URL` (`pURL`) on `document`
        if (xml.contains("name=\"document\"") || xml.contains("extends=\"document\""))
            && xml.contains("name=\"URL\"")
            && xml.contains("code=\"pURL\"")
        {
            return .documentUrlBrowser
        }

        return .none
    }

    private static func runTabScript(_ source: String, appName: String) -> GrabbedContext? {
        var error: NSDictionary?
        guard let script = NSAppleScript(source: source) else { return nil }
        let descriptor = script.executeAndReturnError(&error)
        guard error == nil, let output = descriptor.stringValue else { return nil }

        let lines = output.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false)
        let url = lines.first.map(String.init)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let title = lines.count > 1
            ? String(lines[1]).trimmingCharacters(in: .whitespacesAndNewlines)
            : nil

        guard url.hasPrefix("http://") || url.hasPrefix("https://") else {
            return nil
        }
        return GrabbedContext(
            url: url,
            title: title,
            text: url,
            sourceApp: appName,
            fromClipboard: false
        )
    }

    // MARK: - Universal Accessibility (AXUIElement) Extraction

    /// The flag is true when all we found is the window's document path, with no URL or selection.
    private static func captureViaAccessibility(
        app: NSRunningApplication, appName: String
    ) -> (context: GrabbedContext, isDocumentOnly: Bool)? {
        let axApp = AXUIElementCreateApplication(app.processIdentifier)

        let windowTitle: String?
        var windowDocURL: String?
        let frontWindow = axElementAttr(axApp, kAXFocusedWindowAttribute)
            ?? axElementAttr(axApp, kAXMainWindowAttribute)

        if let win = frontWindow {
            windowTitle = axStringAttr(win, kAXTitleAttribute)
            if let doc = axStringAttr(win, kAXDocumentAttribute), !doc.isEmpty {
                windowDocURL = doc
            }
        } else {
            windowTitle = nil
        }

        // 1. Check currently selected text in focused element (works in Slack, Notion, Obsidian, PDFs, browsers, editors)
        var selectedText: String?
        if let focused = axElementAttr(axApp, kAXFocusedUIElementAttribute),
           let sel = axStringAttr(focused, kAXSelectedTextAttribute)?
               .trimmingCharacters(in: .whitespacesAndNewlines),
           !sel.isEmpty
        {
            selectedText = sel
        }

        // 2. Look for a web URL in AXDocument, AXWebArea (`AXURL`), or browser address bar (`AXTextField`/`AXComboBox`)
        var foundURL: String? = normalizeWebURL(windowDocURL)
        if foundURL == nil, let win = frontWindow {
            var budget = 140
            foundURL = findURLInAccessibilityTree(element: win, depth: 0, maxDepth: 7, budget: &budget)
        }

        // Prefer selected text + URL if both exist (e.g. highlighted quote in Firefox/Zen or Notion/Slack)
        if let sel = selectedText {
            let url = foundURL ?? extractFirstURL(from: sel)
            let context = GrabbedContext(
                url: url,
                title: windowTitle,
                text: url ?? sel,
                sourceApp: appName,
                fromClipboard: false,
                selectedText: sel
            )
            return (context, false)
        }

        if let url = foundURL {
            let context = GrabbedContext(
                url: url,
                title: windowTitle,
                text: url,
                sourceApp: appName,
                fromClipboard: false
            )
            return (context, false)
        }

        // Native document path (e.g., Preview PDF, Obsidian note, Xcode/VS Code file)
        if let doc = windowDocURL, !doc.isEmpty {
            let context = GrabbedContext(
                url: nil,
                title: windowTitle,
                text: doc,
                sourceApp: appName,
                fromClipboard: false
            )
            return (context, true)
        }

        return nil
    }

    private static func findURLInAccessibilityTree(
        element: AXUIElement,
        depth: Int,
        maxDepth: Int,
        budget: inout Int
    ) -> String? {
        guard depth <= maxDepth, budget > 0 else { return nil }
        budget -= 1

        let role = axStringAttr(element, kAXRoleAttribute) ?? ""

        // Firefox, Zen, Safari, Chromium, Electron webviews expose AXURL directly on AXWebArea
        if role == "AXWebArea" {
            if let url = axURLStringAttr(element, "AXURL"), let norm = normalizeWebURL(url) {
                return norm
            }
        }

        // Browser address bars are typically AXTextField / AXComboBox with a URL value or URL role description
        if role == kAXTextFieldRole || role == kAXComboBoxRole {
            if let val = axStringAttr(element, kAXValueAttribute), let norm = normalizeWebURL(val) {
                return norm
            }
        }

        var childrenRef: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &childrenRef)
        guard err == .success, let children = childrenRef as? [AXUIElement] else {
            return nil
        }

        for child in children {
            if budget <= 0 { break }
            if let hit = findURLInAccessibilityTree(element: child, depth: depth + 1, maxDepth: maxDepth, budget: &budget) {
                return hit
            }
        }
        return nil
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
        return nil
    }

    private static func axURLStringAttr(_ element: AXUIElement, _ attr: String) -> String? {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attr as CFString, &ref) == .success,
              let ref
        else { return nil }
        if let url = ref as? URL { return url.absoluteString }
        if let nsurl = ref as? NSURL { return nsurl.absoluteString }
        if let str = ref as? String { return str }
        return nil
    }

    private static func normalizeWebURL(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("http://") || trimmed.hasPrefix("https://") {
            return trimmed
        }
        return nil
    }

    static func extractFirstURL(from text: String) -> String? {
        for token in text.components(separatedBy: .whitespacesAndNewlines) {
            if (token.hasPrefix("http://") || token.hasPrefix("https://")),
               URL(string: token) != nil
            {
                return token
            }
        }
        return nil
    }
}
