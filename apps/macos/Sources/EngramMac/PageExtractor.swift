import AppKit
import ApplicationServices
import Foundation

enum ExtractionSource: String, Sendable {
    case appleScriptJS, accessibility, none
}

/// What the HUD read from the page or document open in the target app.
struct ExtractedPageContext: Sendable, Equatable {
    var bodyMarkdown: String?
    var wordCount: Int = 0
    var title: String?
    var author: String?
    var thumbnailURL: String?
    var selectedText: String?
    /// YouTube playback position, only when past the first 5 seconds.
    var currentTimestampSecs: Int?
    /// `video`, `tweet`, `article`, or `link`.
    var captureTypeHint: String?
    var source: ExtractionSource = .none

    static let empty = ExtractedPageContext()

    /// Enough text to save in place of a server-side fetch.
    var hasRichBody: Bool {
        wordCount >= 40 || (bodyMarkdown?.count ?? 0) >= 200
    }
}

/// Reads the live page from the target app without a browser extension.
///
/// Tier A runs a script in the active tab through Apple Events. Browsers ship with that off
/// ("Allow JavaScript from Apple Events"), so Tier B walks the Accessibility tree instead,
/// which needs no browser setting.
enum PageExtractor {
    static let maxBodyChars = 28_000

    static func extract(pid: pid_t, bundleID: String?, url: String?) async -> ExtractedPageContext {
        await Task.detached(priority: .userInitiated) {
            extractBlocking(pid: pid, bundleID: bundleID, url: url)
        }.value
    }

    /// Blocks for up to a couple of seconds. Call off the main thread.
    static func extractBlocking(pid: pid_t, bundleID: String?, url: String?) -> ExtractedPageContext {
        let webURL = url.flatMap(normalizedWebURL)
        if let bundleID, let webURL, let page = JavaScriptTier.run(bundleID: bundleID, url: webURL) {
            return finalize(page, url: webURL)
        }
        if AXIsProcessTrusted(), let page = AccessibilityTier.run(pid: pid, url: webURL) {
            return finalize(page, url: webURL)
        }
        return .empty
    }

    /// Caps the body, counts words, and fills in what the URL alone can tell.
    static func finalize(_ raw: ExtractedPageContext, url: String?) -> ExtractedPageContext {
        var page = raw
        if var body = page.bodyMarkdown?.trimmingCharacters(in: .whitespacesAndNewlines), !body.isEmpty {
            if body.count > maxBodyChars {
                body = String(body.prefix(maxBodyChars))
                if let cut = body.range(of: "\n", options: .backwards),
                   body.distance(from: body.startIndex, to: cut.lowerBound) > maxBodyChars / 2
                {
                    body = String(body[..<cut.lowerBound])
                }
            }
            page.bodyMarkdown = body
            page.wordCount = wordCount(body)
        } else {
            page.bodyMarkdown = nil
            page.wordCount = 0
        }
        page.title = nonEmpty(page.title)
        page.author = nonEmpty(page.author)
        page.thumbnailURL = nonEmpty(page.thumbnailURL)
        page.selectedText = nonEmpty(page.selectedText)
        if let secs = page.currentTimestampSecs, secs <= 5 {
            page.currentTimestampSecs = nil
        }
        if isYouTubeWatchURL(url) {
            page.captureTypeHint = CaptureKind.video.apiValue
            if page.thumbnailURL == nil, let id = youTubeVideoID(url) {
                page.thumbnailURL = "https://i.ytimg.com/vi/\(id)/hqdefault.jpg"
            }
        } else {
            page.currentTimestampSecs = nil
        }
        if isXURL(url), page.author == nil, let handle = xHandle(url) {
            page.author = "@\(handle)"
        }
        return page
    }

    // MARK: - URL helpers

    static func normalizedWebURL(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("http://") || trimmed.hasPrefix("https://") else { return nil }
        return trimmed
    }

    static func host(_ url: String?) -> String? {
        guard let url, let host = URLComponents(string: url)?.host?.lowercased() else { return nil }
        var trimmed = host
        for prefix in ["www.", "m.", "mobile."] where trimmed.hasPrefix(prefix) {
            trimmed.removeFirst(prefix.count)
        }
        return trimmed
    }

    static func isYouTubeWatchURL(_ url: String?) -> Bool {
        youTubeVideoID(url) != nil
    }

    static func youTubeVideoID(_ url: String?) -> String? {
        guard let url, let comps = URLComponents(string: url), let host = host(url) else { return nil }
        let path = comps.path.split(separator: "/").map(String.init)
        if host == "youtu.be" {
            return path.first.flatMap(nonEmpty)
        }
        guard host == "youtube.com" || host.hasSuffix(".youtube.com") else { return nil }
        if path.first == "watch" {
            return comps.queryItems?.first { $0.name == "v" }?.value.flatMap(nonEmpty)
        }
        if path.count >= 2, ["shorts", "live", "embed"].contains(path[0]) {
            return nonEmpty(path[1])
        }
        return nil
    }

    static func isXURL(_ url: String?) -> Bool {
        guard let host = host(url) else { return false }
        return host == "x.com" || host == "twitter.com"
    }

    /// The account in `x.com/<handle>/status/...` or `x.com/<handle>/article/...`.
    static func xHandle(_ url: String?) -> String? {
        guard isXURL(url), let url, let comps = URLComponents(string: url) else { return nil }
        let path = comps.path.split(separator: "/").map(String.init)
        guard path.count >= 2, ["status", "article"].contains(path[1]), path[0] != "i" else { return nil }
        return path[0]
    }

    /// The capture type the URL alone implies, for the badge before anything loads.
    static func urlCaptureTypeHint(_ url: String?) -> String? {
        if isYouTubeWatchURL(url) { return CaptureKind.video.apiValue }
        guard isXURL(url), let url, let path = URLComponents(string: url)?.path else { return nil }
        if path.contains("/article/") { return CaptureKind.article.apiValue }
        if path.contains("/status/") { return CaptureKind.tweet.apiValue }
        return nil
    }

    /// Adds `t=<secs>` to a YouTube URL. A `t` already in the URL is kept as it is.
    static func youTubeURL(_ url: String, atSeconds secs: Int) -> String {
        guard isYouTubeWatchURL(url), secs > 0, var comps = URLComponents(string: url) else { return url }
        var items = comps.queryItems ?? []
        if items.contains(where: { $0.name == "t" }) { return url }
        items.append(URLQueryItem(name: "t", value: "\(secs)"))
        comps.queryItems = items
        return comps.string ?? url
    }

    // MARK: - Text helpers

    /// Parses a playback position from a seek bar label.
    /// Handles `4 Minutes 12 Seconds of 12 Minutes 34 Seconds`, `1 Hour 2 Minutes 5 Seconds`,
    /// `4:12 / 12:34`, and `1:02:05`. Returns the first (current) position.
    static func parsePlaybackSeconds(_ raw: String) -> Int? {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }

        if let clock = text.range(of: #"\d{1,2}(:\d{2}){1,2}"#, options: .regularExpression) {
            let parts = text[clock].split(separator: ":").compactMap { Int($0) }
            return parts.reduce(0) { $0 * 60 + $1 }
        }

        var current = text
        if let of = current.range(of: " of ", options: .caseInsensitive) {
            current = String(current[..<of.lowerBound])
        }
        let pattern = #"(\d+)\s*(hours?|hrs?|minutes?|mins?|seconds?|secs?)\b"#
        guard let regex = try? NSRegularExpression(pattern: pattern, options: .caseInsensitive) else { return nil }
        let ns = current as NSString
        var total = 0
        var matched = false
        for match in regex.matches(in: current, range: NSRange(location: 0, length: ns.length)) {
            guard let value = Int(ns.substring(with: match.range(at: 1))) else { continue }
            let unit = ns.substring(with: match.range(at: 2)).lowercased()
            matched = true
            if unit.hasPrefix("h") {
                total += value * 3600
            } else if unit.hasPrefix("m") {
                total += value * 60
            } else {
                total += value
            }
        }
        return matched ? total : nil
    }

    /// Words that contain at least one letter or digit, so `#` and `-` markers don't count.
    static func wordCount(_ text: String) -> Int {
        text.split(whereSeparator: \.isWhitespace)
            .filter { $0.contains { $0.isLetter || $0.isNumber } }
            .count
    }

    /// An AppleScript string literal, quotes included.
    static func appleScriptStringLiteral(_ text: String) -> String {
        let escaped = text
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
        return "\"\(escaped)\""
    }

    static func nonEmpty(_ text: String?) -> String? {
        guard let trimmed = text?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
        return trimmed
    }
}

// MARK: - Tier A: JavaScript in the active tab

private enum JavaScriptTier {
    enum Dialect {
        /// Chromium-based: `execute <tab> javascript "..."`.
        case chromium
        /// Safari and Orion: `do JavaScript "..." in <document>`.
        case webKit
        case unsupported
    }

    private static let lock = NSLock()
    private static var dialects: [String: Dialect] = [:]
    /// Browsers that refused recently, so the next capture skips straight to Tier B.
    private static var refusedUntil: [String: Date] = [:]
    private static let refusalBackoff: TimeInterval = 120
    private static let timeout: TimeInterval = 2.5

    private struct Payload: Decodable {
        var href: String?
        var title: String?
        var author: String?
        var thumbnailUrl: String?
        var selectedText: String?
        var currentTimestampSecs: Int?
        var captureType: String?
        var bodyMarkdown: String?
    }

    static func run(bundleID: String, url: String) -> ExtractedPageContext? {
        let now = Date()
        let dialect: Dialect = lock.withLock {
            if let until = refusedUntil[bundleID], until > now { return .unsupported }
            if let cached = dialects[bundleID] { return cached }
            let detected = detectDialect(bundleID: bundleID)
            dialects[bundleID] = detected
            return detected
        }

        let app = PageExtractor.appleScriptStringLiteral(bundleID)
        let js = PageExtractor.appleScriptStringLiteral(script)
        let source: String
        switch dialect {
        case .chromium:
            source = "tell application id \(app) to execute active tab of front window javascript \(js)"
        case .webKit:
            source = "tell application id \(app) to do JavaScript \(js) in front document"
        case .unsupported:
            return nil
        }

        guard let output = runOSAScript(source) else {
            lock.withLock { refusedUntil[bundleID] = Date().addingTimeInterval(refusalBackoff) }
            return nil
        }
        guard let data = output.data(using: .utf8),
              let payload = try? JSONDecoder().decode(Payload.self, from: data)
        else { return nil }

        // The user may have switched tabs since the HUD opened. Don't save another page's text.
        if let href = payload.href, PageExtractor.host(href) != PageExtractor.host(url) {
            return nil
        }

        return ExtractedPageContext(
            bodyMarkdown: payload.bodyMarkdown,
            title: payload.title,
            author: payload.author,
            thumbnailURL: payload.thumbnailUrl,
            selectedText: payload.selectedText,
            currentTimestampSecs: payload.currentTimestampSecs,
            captureTypeHint: payload.captureType,
            source: .appleScriptJS
        )
    }

    private static func detectDialect(bundleID: String) -> Dialect {
        guard let appURL = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleID),
              let xml = ContextGrabber.scriptingDefinitionXML(bundleURL: appURL)
        else { return .unsupported }
        if xml.contains("name=\"execute\""), xml.contains("name=\"javascript\"") {
            return .chromium
        }
        if xml.contains("name=\"do JavaScript\"") {
            return .webKit
        }
        return .unsupported
    }

    /// Runs AppleScript in a child `osascript`, since `NSAppleScript` is main-thread only.
    /// Returns stdout, or nil on a non-zero exit or timeout.
    private static func runOSAScript(_ source: String) -> String? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        let stdin = Pipe()
        let stdout = Pipe()
        process.standardInput = stdin
        process.standardOutput = stdout
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return nil
        }
        stdin.fileHandleForWriting.write(Data(source.utf8))
        try? stdin.fileHandleForWriting.close()

        DispatchQueue.global().asyncAfter(deadline: .now() + timeout) { [process] in
            if process.isRunning { process.terminate() }
        }
        // Read before waiting: a body near the cap can outgrow the pipe buffer.
        let data = stdout.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { return nil }
        return String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Self-contained; returns `JSON.stringify` of the fields `Payload` decodes.
    private static let script = #"""
    (function(){
    var d=document,loc=location,host=loc.hostname.replace(/^(www|m|mobile)\./,'');
    function meta(s){var e=d.querySelector(s);return e?(e.getAttribute('content')||'').trim():''}
    function txt(e){return e?(e.innerText||e.textContent||'').trim():''}
    function flat(s){return String(s||'').split('\n').map(function(l){return l.replace(/[ \t ]+/g,' ').trim()}).filter(Boolean).join('\n')}
    function md(root){
    var c=root.cloneNode(true);
    [].forEach.call(c.querySelectorAll('nav,aside,footer,header,script,style,noscript,svg,iframe,form,button'),function(e){e.remove()});
    var out=[],seen={};
    [].forEach.call(c.querySelectorAll('h1,h2,h3,h4,h5,h6,p,li,blockquote,pre'),function(e){
    if(e.parentElement&&e.parentElement.closest('li,blockquote,pre'))return;
    var g=e.tagName,t=g==='PRE'?String(e.textContent||'').replace(/\s+$/,''):flat(e.textContent).replace(/\n/g,' ');
    if(!t||seen[t])return;seen[t]=1;
    if(g==='H1')t='# '+t;else if(g==='H2')t='## '+t;else if(/^H[3-6]$/.test(g))t='### '+t;
    else if(g==='LI')t='- '+t;else if(g==='BLOCKQUOTE')t='> '+t;else if(g==='PRE')t='```\n'+t+'\n```';
    out.push(t)});
    var s='';out.forEach(function(t,i){s+=(i?(t.slice(0,2)==='- '&&out[i-1].slice(0,2)==='- '?'\n':'\n\n'):'')+t});
    if(s.length<200){var f=flat(c.textContent);if(f.length>s.length)s=f}
    return s}
    var r={href:loc.href,title:'',author:'',thumbnailUrl:'',selectedText:'',currentTimestampSecs:null,captureType:'link',bodyMarkdown:''};
    try{r.selectedText=String(window.getSelection()||'').trim().slice(0,10000)}catch(e){}
    r.title=meta('meta[property="og:title"]')||d.title||'';
    r.author=meta('meta[name="author"]')||meta('meta[property="article:author"]');
    r.thumbnailUrl=meta('meta[property="og:image"]');
    if(/(^|\.)youtube\.com$/.test(host)||host==='youtu.be'){
    r.captureType='video';
    var v=d.querySelector('video'),t=Math.floor(v&&v.currentTime||0);if(t>5)r.currentTimestampSecs=t;
    var h=txt(d.querySelector('h1.ytd-watch-metadata,#title h1'));if(h)r.title=h;
    var ch=txt(d.querySelector('ytd-video-owner-renderer #channel-name a,#owner #channel-name a'));if(ch)r.author=ch;
    var id=new URLSearchParams(loc.search).get('v');if(id)r.thumbnailUrl='https://i.ytimg.com/vi/'+id+'/hqdefault.jpg';
    r.bodyMarkdown=flat(txt(d.querySelector('ytd-watch-metadata #description-inline-expander,#description-inline-expander')));
    }else if(/^(x|twitter)\.com$/.test(host)){
    var pm=loc.pathname.match(/^\/([^\/]+)\/(status|article)\//),primary=pm&&pm[1]!=='i'?pm[1]:'';
    var art=d.querySelector('[data-testid="twitterArticleReadView"]');
    if(art){r.captureType='article';r.bodyMarkdown=md(art)}
    else{
    r.captureType='tweet';
    function who(el){var a=el.querySelector('[data-testid="User-Name"] a[href^="/"]');return a?(a.getAttribute('href').split('/')[1]||''):''}
    var tw=[].slice.call(d.querySelectorAll('article[data-testid="tweet"]'));
    if(!primary&&tw.length)primary=who(tw[0]);
    var parts=[];
    tw.forEach(function(el){
    if(primary&&who(el).toLowerCase()!==primary.toLowerCase())return;
    var s=flat(txt(el.querySelector('[data-testid="tweetText"]')));
    if(s&&parts.indexOf(s)<0)parts.push(s)});
    r.bodyMarkdown=parts.join('\n\n---\n\n');
    }
    if(primary)r.author='@'+primary;
    }else{
    var root=d.querySelector('article')||d.querySelector('main')||d.querySelector('[role="main"]')||d.body;
    r.bodyMarkdown=root?md(root):'';
    r.captureType=r.bodyMarkdown.split(/\s+/).length>=180?'article':'link';
    }
    r.bodyMarkdown=String(r.bodyMarkdown||'').slice(0,28000);
    return JSON.stringify(r);
    })()
    """#
}

// MARK: - Tier B: Accessibility tree

private enum AccessibilityTier {
    static let nodeBudget = 2_800
    static let walkDeadline: TimeInterval = 0.3
    static let webTreeWait: TimeInterval = 1.2

    static func run(pid: pid_t, url: String?) -> ExtractedPageContext? {
        // Bound every AX call this process makes; the default waits 6 seconds on a busy app.
        AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 0.35)

        let app = AXUIElementCreateApplication(pid)
        // Chromium and Electron build their web tree only for assistive apps that ask.
        let justEnabled = enableManualAccessibility(app)

        guard let window = AX.element(app, kAXFocusedWindowAttribute)
            ?? AX.element(app, kAXMainWindowAttribute)
            ?? AX.elements(app, kAXWindowsAttribute).first
        else { return nil }

        // WebKit and Chromium build the web tree on the first AX query, so it can start out empty.
        var targets = ContentTargets.find(in: window)
        if url != nil || justEnabled {
            var waited: TimeInterval = 0
            while targets.webArea == nil || targets.webAreaIsEmpty, waited < webTreeWait {
                Thread.sleep(forTimeInterval: 0.15)
                waited += 0.15
                targets = ContentTargets.find(in: window)
            }
        }

        if let webArea = targets.webArea {
            return extractWeb(webArea: webArea, windowTitle: AX.string(window, kAXTitleAttribute), url: url)
        }
        guard url == nil else { return nil }
        return extractNative(targets: targets, windowTitle: AX.string(window, kAXTitleAttribute))
    }

    private static func enableManualAccessibility(_ app: AXUIElement) -> Bool {
        let attribute = "AXManualAccessibility" as CFString
        var current: CFTypeRef?
        if AXUIElementCopyAttributeValue(app, attribute, &current) == .success,
           (current as? Bool) == true
        {
            return false
        }
        return AXUIElementSetAttributeValue(app, attribute, kCFBooleanTrue) == .success
    }

    private static func extractWeb(webArea: AXUIElement, windowTitle: String?, url: String?) -> ExtractedPageContext? {
        // Skip a web area showing another page than the one captured.
        if let url, let areaURL = AX.urlString(webArea, "AXURL"),
           areaURL.hasPrefix("http"), PageExtractor.host(areaURL) != PageExtractor.host(url)
        {
            return nil
        }
        let pageTitle = PageExtractor.nonEmpty(AX.string(webArea, kAXTitleAttribute)) ?? windowTitle
        let deadline = DispatchTime.now().uptimeNanoseconds + UInt64(walkDeadline * 1_000_000_000)

        if PageExtractor.isYouTubeWatchURL(url) {
            var budget = 1_800
            let secs = YouTubeSeekScanner.position(in: webArea, budget: &budget, deadline: deadline)
            var title = pageTitle
            if let t = title, t.hasSuffix(" - YouTube") { title = String(t.dropLast(" - YouTube".count)) }
            return ExtractedPageContext(
                title: title,
                currentTimestampSecs: secs,
                captureTypeHint: CaptureKind.video.apiValue,
                source: .accessibility
            )
        }

        let isX = PageExtractor.isXURL(url)
        let walker = MarkdownWalker(
            budget: nodeBudget, deadline: deadline,
            isX: isX, xHandle: PageExtractor.xHandle(url)
        )
        var markdown = ""
        if let preferred = walker.findPreferredRoot(in: webArea) {
            walker.walk(preferred)
            markdown = walker.markdown
        }
        if PageExtractor.wordCount(markdown) < 60 {
            walker.reset()
            walker.walk(webArea)
            let full = walker.markdown
            if PageExtractor.wordCount(full) > PageExtractor.wordCount(markdown) { markdown = full }
        }

        let words = PageExtractor.wordCount(markdown)
        let hint: String? = if isX {
            (url?.contains("/article/") == true || (walker.headingCount > 0 && words >= 180))
                ? CaptureKind.article.apiValue : CaptureKind.tweet.apiValue
        } else if url != nil {
            words >= 180 ? CaptureKind.article.apiValue : CaptureKind.link.apiValue
        } else {
            nil
        }
        return ExtractedPageContext(
            bodyMarkdown: markdown,
            title: pageTitle,
            captureTypeHint: hint,
            source: .accessibility
        )
    }

    /// Notes, TextEdit, Xcode: a text area holds the whole document. Otherwise walk the main scroll area.
    private static func extractNative(targets: ContentTargets, windowTitle: String?) -> ExtractedPageContext? {
        if let text = targets.textAreaValue, PageExtractor.wordCount(text) >= 5 {
            return ExtractedPageContext(bodyMarkdown: text, title: windowTitle, source: .accessibility)
        }
        guard let scrollArea = targets.scrollArea else { return nil }
        let deadline = DispatchTime.now().uptimeNanoseconds + UInt64(walkDeadline * 1_000_000_000)
        let walker = MarkdownWalker(budget: nodeBudget, deadline: deadline, isX: false, xHandle: nil)
        walker.walk(scrollArea)
        let markdown = walker.markdown
        guard !markdown.isEmpty else { return nil }
        return ExtractedPageContext(bodyMarkdown: markdown, title: windowTitle, source: .accessibility)
    }
}

/// The content-bearing elements of a window: its largest web area, text area, and scroll area.
private struct ContentTargets {
    var webArea: AXUIElement?
    var webAreaIsEmpty = true
    var textAreaValue: String?
    var scrollArea: AXUIElement?

    static func find(in window: AXUIElement) -> ContentTargets {
        var targets = ContentTargets()
        var bestWebArea: CGFloat = 0
        var bestScrollArea: CGFloat = 0
        var queue: [(AXUIElement, Int)] = [(window, 0)]
        var index = 0
        var budget = 700

        while index < queue.count, budget > 0 {
            let (element, depth) = queue[index]
            index += 1
            budget -= 1
            let node = AXNode.fetch(element)
            if AXNode.isChrome(node) { continue }

            switch node.role {
            case "AXWebArea":
                let area = AX.area(element)
                if area > bestWebArea {
                    bestWebArea = area
                    targets.webArea = element
                    targets.webAreaIsEmpty = node.children.isEmpty
                }
                continue // nested web areas are iframes
            case kAXTextAreaRole:
                if let value = node.value as? String, value.count > (targets.textAreaValue?.count ?? 0) {
                    targets.textAreaValue = value
                }
                continue
            case kAXScrollAreaRole:
                let area = AX.area(element)
                if area > bestScrollArea {
                    bestScrollArea = area
                    targets.scrollArea = element
                }
            default:
                break
            }
            if depth < 18 {
                queue.append(contentsOf: node.children.map { ($0, depth + 1) })
            }
        }
        return targets
    }
}

/// One AX element's attributes, fetched in a single IPC round trip.
private struct AXNode {
    var role = ""
    var subrole = ""
    var value: Any?
    var title: String?
    var detail: String?
    var children: [AXUIElement] = []

    private static let attributes = [
        kAXRoleAttribute, kAXSubroleAttribute, kAXValueAttribute,
        kAXTitleAttribute, kAXDescriptionAttribute, kAXChildrenAttribute,
    ] as CFArray

    static func fetch(_ element: AXUIElement) -> AXNode {
        var raw: CFArray?
        guard AXUIElementCopyMultipleAttributeValues(element, attributes, AXCopyMultipleAttributeOptions(), &raw) == .success,
              let values = raw as? [Any], values.count == 6
        else { return AXNode() }
        let usable = values.map { isError($0) ? nil : $0 }
        return AXNode(
            role: usable[0] as? String ?? "",
            subrole: usable[1] as? String ?? "",
            value: usable[2],
            title: usable[3] as? String,
            detail: usable[4] as? String,
            children: usable[5] as? [AXUIElement] ?? []
        )
    }

    /// Missing attributes come back as AXValue-wrapped errors.
    private static func isError(_ value: Any) -> Bool {
        let ref = value as CFTypeRef
        guard CFGetTypeID(ref) == AXValueGetTypeID() else { return false }
        return AXValueGetType(ref as! AXValue) == .axError
    }

    static let skippedRoles: Set<String> = [
        "AXToolbar", "AXMenuBar", "AXMenu", "AXMenuItem", "AXTabGroup", "AXScrollBar",
        "AXBanner", "AXNavigation", "AXButton", "AXMenuButton", "AXPopUpButton", "AXCheckBox",
        "AXRadioButton", "AXTextField", "AXSearchField", "AXComboBox", "AXSlider", "AXImage",
    ]
    static let skippedSubroles: Set<String> = [
        "AXLandmarkNavigation", "AXLandmarkBanner", "AXLandmarkComplementary",
        "AXLandmarkContentInfo", "AXLandmarkSearch",
    ]

    /// Navigation, toolbars, and controls: never page content.
    static func isChrome(_ node: AXNode) -> Bool {
        skippedRoles.contains(node.role) || skippedSubroles.contains(node.subrole)
    }

    var isMainOrArticle: Bool {
        subrole == "AXLandmarkMain" || subrole == "AXDocumentArticle" || role == "AXArticle"
    }

    var isArticle: Bool {
        subrole == "AXDocumentArticle" || role == "AXArticle"
    }

    var stringValue: String? {
        value as? String
    }
}

/// Builds reading-order Markdown from an AX subtree within a node budget and a deadline.
private final class MarkdownWalker {
    private var budget: Int
    private let deadline: UInt64
    private let isX: Bool
    private let xHandle: String?
    private(set) var lines: [String] = []
    private(set) var headingCount = 0

    init(budget: Int, deadline: UInt64, isX: Bool, xHandle: String?) {
        self.budget = budget
        self.deadline = deadline
        self.isX = isX
        self.xHandle = xHandle?.lowercased()
    }

    /// Blocks separated by blank lines; consecutive list items stay a tight list.
    var markdown: String {
        var out = ""
        for (index, line) in lines.enumerated() {
            if index > 0 {
                out += line.hasPrefix("- ") && lines[index - 1].hasPrefix("- ") ? "\n" : "\n\n"
            }
            out += line
        }
        return out
    }

    /// Clears the output but keeps spending the same budget and deadline.
    func reset() {
        lines = []
        headingCount = 0
    }

    private var isExhausted: Bool {
        budget <= 0 || DispatchTime.now().uptimeNanoseconds >= deadline
    }

    /// nil once the budget or deadline runs out, which unwinds every caller.
    private func fetch(_ element: AXUIElement) -> AXNode? {
        guard !isExhausted else { return nil }
        budget -= 1
        return AXNode.fetch(element)
    }

    /// The first main landmark or article, breadth first.
    func findPreferredRoot(in root: AXUIElement) -> AXUIElement? {
        var queue: [(AXUIElement, Int)] = [(root, 0)]
        var index = 0
        var searched = 0
        while index < queue.count, searched < 400 {
            let (element, depth) = queue[index]
            index += 1
            searched += 1
            guard let node = fetch(element) else { return nil }
            if AXNode.isChrome(node) { continue }
            if depth > 0, node.isMainOrArticle { return element }
            if depth < 12 {
                queue.append(contentsOf: node.children.map { ($0, depth + 1) })
            }
        }
        return nil
    }

    func walk(_ element: AXUIElement) {
        guard let node = fetch(element) else { return }
        walkChildren(of: node)
    }

    private func walkChildren(of node: AXNode) {
        var inline = InlineRun()
        for child in node.children {
            guard let n = fetch(child) else { break }
            if AXNode.isChrome(n) { continue }
            switch n.role {
            case kAXStaticTextRole:
                inline.append(n.stringValue ?? "")
            case "AXLink":
                if let text = inlineText(of: n, depth: 0) {
                    inline.append(text)
                } else {
                    emit(inline.take())
                    walkChildren(of: n)
                }
            case "AXHeading":
                emit(inline.take())
                emitHeading(n)
            case kAXListRole:
                emit(inline.take())
                emitList(n)
            case "AXListItem":
                emit(inline.take())
                emitListItem(n)
            case kAXTextAreaRole:
                emit(inline.take())
                emit(n.stringValue ?? "")
            default:
                emit(inline.take())
                if isX, n.isArticle {
                    walkPost(n)
                } else {
                    walkChildren(of: n)
                }
            }
        }
        emit(inline.take())
    }

    /// On an X status page, keeps only the posts by the account in the URL.
    private func walkPost(_ node: AXNode) {
        let before = lines.count
        walkChildren(of: node)
        guard let handle = xHandle, lines.count > before else { return }
        let post = lines[before...]
        let byAuthor = post.contains { $0.lowercased().contains("@\(handle)") }
        if !byAuthor {
            lines.removeSubrange(before...)
        } else {
            lines.removeAll { $0.lowercased() == "@\(handle)" }
        }
    }

    private func emitHeading(_ node: AXNode) {
        let text = PageExtractor.nonEmpty(node.title) ?? deepText(of: node, depth: 0)
        let level: Int = if let number = node.value as? NSNumber, number.intValue > 0 {
            min(number.intValue, 3)
        } else {
            2
        }
        if emit(text, prefix: String(repeating: "#", count: level) + " ") {
            headingCount += 1
        }
    }

    private func emitList(_ node: AXNode) {
        for child in node.children {
            guard let item = fetch(child) else { return }
            if AXNode.isChrome(item) { continue }
            if item.role == kAXListRole {
                emitList(item)
            } else {
                emitListItem(item)
            }
        }
    }

    private func emitListItem(_ node: AXNode) {
        emit(deepText(of: node, depth: 0), prefix: "- ")
    }

    /// A link's text when it holds only text, nil when it wraps headings or blocks.
    private func inlineText(of node: AXNode, depth: Int) -> String? {
        var run = InlineRun()
        for child in node.children {
            guard let n = fetch(child) else { break }
            switch n.role {
            case kAXStaticTextRole:
                run.append(n.stringValue ?? "")
            case "AXImage":
                continue
            case kAXGroupRole, "AXLink":
                guard depth < 2, let nested = inlineText(of: n, depth: depth + 1) else { return nil }
                run.append(nested)
            default:
                return nil
            }
        }
        let text = run.take()
        return text.isEmpty ? PageExtractor.nonEmpty(node.title ?? node.detail) : text
    }

    /// All text under a node on one line, for headings and list items.
    private func deepText(of node: AXNode, depth: Int) -> String {
        var run = InlineRun()
        collectText(node, depth: depth, into: &run)
        return run.take()
    }

    private func collectText(_ node: AXNode, depth: Int, into run: inout InlineRun) {
        guard depth < 8 else { return }
        for child in node.children {
            guard let n = fetch(child) else { return }
            if AXNode.isChrome(n) { continue }
            if n.role == kAXStaticTextRole {
                run.append(n.stringValue ?? "")
            } else {
                collectText(n, depth: depth + 1, into: &run)
            }
        }
    }

    @discardableResult
    private func emit(_ raw: String, prefix: String = "") -> Bool {
        let text = raw
            .replacingOccurrences(of: #"[ \t\u{00A0}]+"#, with: " ", options: .regularExpression)
            .split(separator: "\n", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .joined(separator: "\n")
            .replacingOccurrences(of: #"\n{3,}"#, with: "\n\n", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !isNoise(text) else { return false }
        let line = prefix + text
        if lines.suffix(3).contains(line) { return false }
        lines.append(line)
        return true
    }

    private static let noise: Set<String> = [
        "share", "reply", "repost", "reposted", "like", "liked", "bookmark", "views", "more", "menu",
        "subscribe", "sign in", "log in", "sign up", "follow", "following", "skip to content",
        "skip to main content", "advertisement", "close", "copy link", "show more", "read more",
    ]
    private static let xNoise: Set<String> = [
        "quote", "translate post", "show replies", "show more replies", "pinned", "ad", "promoted",
        "post your reply", "relevant people", "grok", "·", "who can reply?", "replying to",
    ]

    private func isNoise(_ text: String) -> Bool {
        guard text.count > 2 else { return true }
        let lower = text.lowercased()
        if Self.noise.contains(lower) { return true }
        guard isX else { return false }
        if Self.xNoise.contains(lower) { return true }
        // Engagement counts (`1.2K`, `340`), relative times (`2h`), and labels like `12 Likes`.
        if lower.range(of: #"^[\d.,]+[kmb]?$"#, options: .regularExpression) != nil { return true }
        if lower.range(of: #"^\d+[smhd]$"#, options: .regularExpression) != nil { return true }
        if lower.range(
            of: #"^[\d.,]+[kmb]? (replies|reply|reposts|repost|likes|like|views|view|bookmarks|bookmark|quotes)$"#,
            options: .regularExpression
        ) != nil { return true }
        return false
    }
}

/// Joins static-text runs on one line. Browsers keep the spaces inside each run,
/// so a space is added only between two runs that would otherwise fuse words.
private struct InlineRun {
    private var text = ""

    mutating func append(_ piece: String) {
        guard !piece.isEmpty else { return }
        guard let last = text.last, let first = piece.first else {
            text += piece
            return
        }
        let fuses = (last.isLetter || last.isNumber) && (first.isLetter || first.isNumber)
        text += fuses ? " " + piece : piece
    }

    mutating func take() -> String {
        defer { text = "" }
        return text
    }
}

/// Finds YouTube's seek bar, or its `4:12 / 12:34` time readout, and reads the current position.
private enum YouTubeSeekScanner {
    static func position(in root: AXUIElement, budget: inout Int, deadline: UInt64) -> Int? {
        var queue: [(AXUIElement, Int)] = [(root, 0)]
        var index = 0
        var recentText: [String] = []

        while index < queue.count, budget > 0, DispatchTime.now().uptimeNanoseconds < deadline {
            let (element, depth) = queue[index]
            index += 1
            budget -= 1
            let node = AXNode.fetch(element)

            switch node.role {
            case "AXSlider":
                let labels = [
                    AX.string(element, "AXValueDescription"),
                    node.value as? String,
                    node.title,
                ].compactMap { $0 }
                for label in labels {
                    if let secs = PageExtractor.parsePlaybackSeconds(label) { return secs }
                }
            case kAXStaticTextRole:
                guard let text = node.stringValue?.trimmingCharacters(in: .whitespaces), !text.isEmpty else { break }
                recentText.append(text)
                if recentText.count > 3 { recentText.removeFirst() }
                let joined = recentText.joined(separator: " ")
                if let range = joined.range(
                    of: #"\d{1,2}(:\d{2}){1,2}\s*/\s*\d{1,2}(:\d{2}){1,2}"#, options: .regularExpression
                ) {
                    return PageExtractor.parsePlaybackSeconds(String(joined[range]))
                }
            default:
                break
            }
            if depth < 40 {
                queue.append(contentsOf: node.children.map { ($0, depth + 1) })
            }
        }
        return nil
    }
}

/// Single-attribute AX reads.
private enum AX {
    static func element(_ element: AXUIElement, _ attribute: String) -> AXUIElement? {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attribute as CFString, &ref) == .success,
              let ref, CFGetTypeID(ref) == AXUIElementGetTypeID()
        else { return nil }
        return (ref as! AXUIElement)
    }

    static func elements(_ element: AXUIElement, _ attribute: String) -> [AXUIElement] {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attribute as CFString, &ref) == .success else { return [] }
        return ref as? [AXUIElement] ?? []
    }

    static func string(_ element: AXUIElement, _ attribute: String) -> String? {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attribute as CFString, &ref) == .success else { return nil }
        return ref as? String
    }

    static func urlString(_ element: AXUIElement, _ attribute: String) -> String? {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attribute as CFString, &ref) == .success, let ref else { return nil }
        if let url = ref as? URL { return url.absoluteString }
        return ref as? String
    }

    static func area(_ element: AXUIElement) -> CGFloat {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, kAXSizeAttribute as CFString, &ref) == .success,
              let ref, CFGetTypeID(ref) == AXValueGetTypeID()
        else { return 0 }
        var size = CGSize.zero
        guard AXValueGetValue(ref as! AXValue, .cgSize, &size) else { return 0 }
        return size.width * size.height
    }
}
