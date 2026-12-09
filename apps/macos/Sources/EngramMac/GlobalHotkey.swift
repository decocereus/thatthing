import AppKit
import Carbon
import Foundation

/// A system-wide key combination, in Carbon key codes and modifier masks.
struct HotkeyShortcut: Equatable {
    let keyCode: UInt32
    let modifiers: UInt32

    /// ⌥Space, the design's default for capture.
    static let capture = HotkeyShortcut(keyCode: UInt32(kVK_Space), modifiers: UInt32(optionKey))
    /// ⌥⌘E, the first app's capture shortcut. Used when ⌥Space is taken.
    static let captureFallback = HotkeyShortcut(keyCode: UInt32(kVK_ANSI_E), modifiers: UInt32(cmdKey | optionKey))
    /// ⌥⌘K opens Ask from anywhere.
    static let recall = HotkeyShortcut(keyCode: UInt32(kVK_ANSI_K), modifiers: UInt32(cmdKey | optionKey))

    private static let defaultsKey = "captureShortcut"

    /// The capture shortcut the user picked, or ⌥Space.
    static var savedCapture: HotkeyShortcut {
        get {
            guard let raw = UserDefaults.standard.array(forKey: defaultsKey) as? [Int],
                raw.count == 2,
                let code = UInt32(exactly: raw[0]),
                let mods = UInt32(exactly: raw[1])
            else { return .capture }
            return HotkeyShortcut(keyCode: code, modifiers: mods)
        }
        set { UserDefaults.standard.set([Int(newValue.keyCode), Int(newValue.modifiers)], forKey: defaultsKey) }
    }

    /// From a key event, for recording a new shortcut. Needs at least one of ⌘ ⌥ ⌃.
    init?(event: NSEvent) {
        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
        guard !flags.intersection([.command, .option, .control]).isEmpty else { return nil }
        var mods = 0
        if flags.contains(.command) { mods |= cmdKey }
        if flags.contains(.option) { mods |= optionKey }
        if flags.contains(.control) { mods |= controlKey }
        if flags.contains(.shift) { mods |= shiftKey }
        self.init(keyCode: UInt32(event.keyCode), modifiers: UInt32(mods))
    }

    init(keyCode: UInt32, modifiers: UInt32) {
        self.keyCode = keyCode
        self.modifiers = modifiers
    }

    /// "⌥ Space", "⌥ ⌘ E".
    var display: String {
        var parts: [String] = []
        if modifiers & UInt32(controlKey) != 0 { parts.append("⌃") }
        if modifiers & UInt32(optionKey) != 0 { parts.append("⌥") }
        if modifiers & UInt32(shiftKey) != 0 { parts.append("⇧") }
        if modifiers & UInt32(cmdKey) != 0 { parts.append("⌘") }
        parts.append(Self.keyName(Int(keyCode)))
        return parts.joined(separator: " ")
    }

    private static func keyName(_ code: Int) -> String {
        switch code {
        case kVK_Space: return "Space"
        case kVK_Return: return "↵"
        case kVK_Tab: return "Tab"
        case kVK_Escape: return "esc"
        default:
            guard let keyCode = UInt16(exactly: code) else { return "?" }
            let source = TISCopyCurrentKeyboardLayoutInputSource().takeRetainedValue()
            guard let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) else { return "?" }
            let layout = unsafeBitCast(data, to: CFData.self)
            let ptr = unsafeBitCast(CFDataGetBytePtr(layout), to: UnsafePointer<UCKeyboardLayout>.self)
            var dead: UInt32 = 0
            var chars = [UniChar](repeating: 0, count: 4)
            var length = 0
            UCKeyTranslate(
                ptr, keyCode, UInt16(kUCKeyActionDisplay), 0, UInt32(LMGetKbdType()), OptionBits(kUCKeyTranslateNoDeadKeysBit), &dead, 4,
                &length, &chars)
            return String(utf16CodeUnits: chars, count: length).uppercased()
        }
    }
}

/// Registers any number of global hotkeys behind one Carbon event handler.
/// Each hotkey gets its own `EventHotKeyID`, and the handler routes by that id.
final class GlobalHotkeyCenter {
    private static let signature = OSType(0x454E_4752)  // 'ENGR'

    private var handlers: [UInt32: () -> Void] = [:]
    private var ids: [String: UInt32] = [:]
    private var hotKeyRefs: [UInt32: EventHotKeyRef] = [:]
    private var eventHandler: EventHandlerRef?
    private var nextID: UInt32 = 1

    /// Returns false when the system refuses the combination, usually because another app owns it.
    /// Registers under a name, replacing whatever that name had before.
    @discardableResult
    func register(_ name: String, _ shortcut: HotkeyShortcut, handler: @escaping () -> Void) -> Bool {
        unregister(name)
        let before = nextID
        guard register(shortcut, handler: handler) else { return false }
        ids[name] = before
        return true
    }

    func unregister(_ name: String) {
        guard let id = ids.removeValue(forKey: name), let ref = hotKeyRefs.removeValue(forKey: id) else { return }
        UnregisterEventHotKey(ref)
        handlers[id] = nil
    }

    @discardableResult
    func register(_ shortcut: HotkeyShortcut, handler: @escaping () -> Void) -> Bool {
        installEventHandlerIfNeeded()

        let id = nextID
        nextID += 1
        var ref: EventHotKeyRef?
        let status = RegisterEventHotKey(
            shortcut.keyCode,
            shortcut.modifiers,
            EventHotKeyID(signature: Self.signature, id: id),
            GetApplicationEventTarget(),
            0,
            &ref
        )
        guard status == noErr, let ref else { return false }
        hotKeyRefs[id] = ref
        handlers[id] = handler
        return true
    }

    private func installEventHandlerIfNeeded() {
        guard eventHandler == nil else { return }
        var spec = EventTypeSpec(
            eventClass: OSType(kEventClassKeyboard),
            eventKind: UInt32(kEventHotKeyPressed)
        )
        InstallEventHandler(
            GetApplicationEventTarget(),
            { _, event, userData in
                guard let event, let userData else { return OSStatus(eventNotHandledErr) }
                var hotKeyID = EventHotKeyID()
                let status = GetEventParameter(
                    event,
                    EventParamName(kEventParamDirectObject),
                    EventParamType(typeEventHotKeyID),
                    nil,
                    MemoryLayout<EventHotKeyID>.size,
                    nil,
                    &hotKeyID
                )
                guard status == noErr else { return status }
                let center = Unmanaged<GlobalHotkeyCenter>.fromOpaque(userData).takeUnretainedValue()
                center.fire(id: hotKeyID.id)
                return noErr
            },
            1,
            &spec,
            Unmanaged.passUnretained(self).toOpaque(),
            &eventHandler
        )
    }

    /// Carbon delivers hotkey events on the main thread; the hop keeps handlers out of the event callback.
    private func fire(id: UInt32) {
        guard let handler = handlers[id] else { return }
        DispatchQueue.main.async(execute: handler)
    }

    deinit {
        for ref in hotKeyRefs.values {
            UnregisterEventHotKey(ref)
        }
        if let eventHandler {
            RemoveEventHandler(eventHandler)
        }
    }
}
