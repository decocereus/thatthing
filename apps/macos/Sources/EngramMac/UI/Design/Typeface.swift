import AppKit
import CoreText
import SwiftUI

/// Bundled type. Bricolage Grotesque for headlines and for what the user types in capture,
/// Geist for everything else. Both ship as variable fonts under the SIL Open Font License
/// (see Resources/Fonts/*-OFL.txt), so weights are set on the `wght` axis directly.
enum Typeface {
    private static let wght = 0x7767_6874 // 'wght'
    private static let opsz = 0x6F70_737A // 'opsz'

    private static var registered = false
    private static var cache: [String: NSFont] = [:]

    /// Registers the bundled fonts for this process. Safe to call more than once.
    static func registerBundledFonts() {
        guard !registered else { return }
        registered = true
        for url in fontURLs() {
            CTFontManagerRegisterFontsForURL(url as CFURL, .process, nil)
        }
    }

    /// The bundled Fonts folder: the .app's Resources/Fonts, or SwiftPM's resource bundle next to a dev build.
    static let fontsDirectory: URL? = {
        var dirs: [URL] = []
        if let resources = Bundle.main.resourceURL {
            dirs.append(resources.appendingPathComponent("Fonts"))
            dirs.append(resources.appendingPathComponent("EngramMac_EngramMac.bundle/Fonts"))
            dirs.append(resources.appendingPathComponent("EngramMac_EngramMac.bundle/Contents/Resources/Fonts"))
        }
        if let exe = Bundle.main.executableURL?.deletingLastPathComponent() {
            dirs.append(exe.appendingPathComponent("EngramMac_EngramMac.bundle/Fonts"))
            dirs.append(exe.appendingPathComponent("EngramMac_EngramMac.bundle/Contents/Resources/Fonts"))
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

    static func bricolageNS(_ size: CGFloat, weight: CGFloat = 600) -> NSFont {
        font(family: "Bricolage Grotesque", size: size, weight: weight, opticalSize: true)
            ?? .systemFont(ofSize: size, weight: systemWeight(weight))
    }

    static func geist(_ size: CGFloat, weight: CGFloat = 400) -> Font {
        Font(geistNS(size, weight: weight))
    }

    static func bricolage(_ size: CGFloat, weight: CGFloat = 600) -> Font {
        Font(bricolageNS(size, weight: weight))
    }

    private static func font(family: String, size: CGFloat, weight: CGFloat, opticalSize: Bool) -> NSFont? {
        registerBundledFonts()
        let key = "\(family)|\(size)|\(weight)"
        if let cached = cache[key] { return cached }
        var variations: [Int: CGFloat] = [wght: weight]
        if opticalSize { variations[opsz] = min(96, max(12, size)) }
        let descriptor = CTFontDescriptorCreateWithAttributes([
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

/// The type scale from kit.css, with the Quiet overrides.
enum TextStyle {
    case display      // "What do you need?" 28 Bricolage 600
    case title        // pane titles, 20
    case heading      // item card title, 16
    case cardTitle    // onboarding steps, 19
    case captureInput // 17 Bricolage 500
    case body         // 13
    case bodyMedium
    case bodyLarge    // 14, answers
    case secondary    // 12
    case label        // 11.5 medium, tertiary colour
    case small        // 11

    var font: Font {
        switch self {
        case .display: Typeface.bricolage(28)
        case .title: Typeface.bricolage(20)
        case .heading: Typeface.bricolage(16)
        case .cardTitle: Typeface.bricolage(19)
        case .captureInput: Typeface.bricolage(17, weight: 500)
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
        case .display: 28
        case .title: 20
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

    /// Headlines track at -0.03em, capture input at -0.02em, body text at -0.011em.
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
