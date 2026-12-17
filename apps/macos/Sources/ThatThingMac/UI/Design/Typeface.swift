import AppKit
import CoreText
import SwiftUI

/// Bundled type. Newsreader for the welcome wordmark,
/// Geist for everything else. Both ship as variable fonts under the SIL Open Font License
/// (see Resources/Fonts/*-OFL.txt), so weights are set on the `wght` axis directly.
enum Typeface {
    private static let wght = 0x7767_6874
    private static let opsz = 0x6F70_737A

    private static var registered = false
    private static var cache: [String: NSFont] = [:]

    static func registerBundledFonts() {
        guard !registered else { return }
        registered = true
        for url in fontURLs() {
            CTFontManagerRegisterFontsForURL(url as CFURL, .process, nil)
        }
    }

    static let fontsDirectory: URL? = {
        var dirs: [URL] = []
        if let resources = Bundle.main.resourceURL {
            dirs.append(resources.appendingPathComponent("Fonts"))
            dirs.append(resources.appendingPathComponent("ThatThingMac_ThatThingMac.bundle/Fonts"))
            dirs.append(resources.appendingPathComponent("ThatThingMac_ThatThingMac.bundle/Contents/Resources/Fonts"))
        }
        if let exe = Bundle.main.executableURL?.deletingLastPathComponent() {
            dirs.append(exe.appendingPathComponent("ThatThingMac_ThatThingMac.bundle/Fonts"))
            dirs.append(exe.appendingPathComponent("ThatThingMac_ThatThingMac.bundle/Contents/Resources/Fonts"))
        }
        return dirs.first { dir in
            let files = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? []
            return files.contains { ["ttf", "otf"].contains($0.pathExtension.lowercased()) }
        }
    }()

    private static func fontURLs() -> [URL] {
        guard let dir = fontsDirectory else { return [] }
        let files = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? []
        return files.filter { ["ttf", "otf"].contains($0.pathExtension.lowercased()) }
    }

    static func geistNS(_ size: CGFloat, weight: CGFloat = 400) -> NSFont {
        font(family: "Geist", size: size, weight: weight, opticalSize: false)
            ?? .systemFont(ofSize: size, weight: systemWeight(weight))
    }

    static func newsreaderNS(_ size: CGFloat, weight: CGFloat = 500) -> NSFont {
        font(family: "Newsreader", size: size, weight: weight, opticalSize: true)
            ?? .systemFont(ofSize: size, weight: systemWeight(weight))
    }

    static func geist(_ size: CGFloat, weight: CGFloat = 400) -> Font {
        Font(geistNS(size, weight: weight))
    }

    static func newsreader(_ size: CGFloat, weight: CGFloat = 500) -> Font {
        Font(newsreaderNS(size, weight: weight))
    }

    private static func font(family: String, size: CGFloat, weight: CGFloat, opticalSize: Bool) -> NSFont? {
        registerBundledFonts()
        let key = "\(family)|\(size)|\(weight)"
        if let cached = cache[key] { return cached }
        var variations: [Int: CGFloat] = [wght: weight]
        if opticalSize { variations[opsz] = min(72, max(6, size)) }
        let descriptor = CTFontDescriptorCreateWithAttributes(
            [
                kCTFontFamilyNameAttribute: family,
                kCTFontVariationAttribute: variations as CFDictionary,
            ] as CFDictionary)
        let ct = CTFontCreateWithFontDescriptor(descriptor, size, nil)
        let resolved = CTFontCopyFamilyName(ct) as String
        guard resolved == family else { return nil }
        let font = ct as NSFont
        cache[key] = font
        return font
    }

    private static func systemWeight(_ w: CGFloat) -> NSFont.Weight {
        switch w {
        case ..<450: .regular
        case ..<550: .medium
        default: .semibold
        }
    }
}

enum TextStyle {
    case display
    case title
    case heading
    case cardTitle
    case captureInput
    case body
    case bodyMedium
    case bodyLarge
    case secondary
    case label
    case small

    var font: Font {
        switch self {
        case .display: Typeface.newsreader(size)
        case .title, .heading, .cardTitle: Typeface.geist(size, weight: 580)
        case .captureInput: Typeface.geist(17, weight: 500)
        case .body: Typeface.geist(13)
        case .bodyMedium: Typeface.geist(13, weight: 500)
        case .bodyLarge: Typeface.geist(14)
        case .secondary: Typeface.geist(12)
        case .label: Typeface.geist(11.5, weight: 500)
        case .small: Typeface.geist(11, weight: 500)
        }
    }

    var size: CGFloat {
        switch self {
        case .display: 40
        case .title: 22
        case .heading: 16
        case .cardTitle: 19
        case .captureInput: 17
        case .body, .bodyMedium: 13
        case .bodyLarge: 14
        case .secondary: 12
        case .label: 11.5
        case .small: 11
        }
    }

    var tracking: CGFloat {
        switch self {
        case .display, .title, .heading, .cardTitle: -0.03 * size
        case .captureInput: -0.02 * size
        default: -0.011 * size
        }
    }
}

extension View {
    func textStyle(_ style: TextStyle, _ color: Color = Palette.text) -> some View {
        font(style.font).tracking(style.tracking).foregroundStyle(color)
    }
}
