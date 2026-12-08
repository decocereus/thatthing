import AppKit

/// Dev-only test mode, on when `ENGRAM_DEV_SPACE=<managed space id>` is set.
/// Every window is placed on that desktop, and the app never activates, shows a Dock icon,
/// adds a menu bar item or registers global shortcuts, so test runs leave the
/// desktop in use alone. Uses private CoreGraphics calls; never on in a normal launch.
enum DevSpace {
    typealias CID = UInt32
    @_silgen_name("CGSMainConnectionID") private static func mainConnection() -> CID
    @_silgen_name("CGSAddWindowsToSpaces") private static func add(_ cid: CID, _ windows: CFArray, _ spaces: CFArray)
    @_silgen_name("CGSRemoveWindowsFromSpaces") private static func remove(_ cid: CID, _ windows: CFArray, _ spaces: CFArray)
    @_silgen_name("CGSCopySpacesForWindows") private static func spaces(_ cid: CID, _ mask: Int32, _ windows: CFArray) -> CFArray

    static let target: UInt64? = ProcessInfo.processInfo.environment["ENGRAM_DEV_SPACE"].flatMap(UInt64.init)
    static var isOn: Bool { target != nil }

    private static func spaces(of window: NSWindow) -> [UInt64] {
        (spaces(mainConnection(), 0x7, [window.windowNumber] as CFArray) as? [NSNumber])?.map(\.uint64Value) ?? []
    }

    /// Moves an ordered-in window to the test desktop and off every other one.
    private static func move(_ window: NSWindow, to target: UInt64) {
        let cid = mainConnection()
        let wid = [window.windowNumber] as CFArray
        add(cid, wid, [target] as CFArray)
        let others = spaces(of: window).filter { $0 != target }
        if !others.isEmpty { remove(cid, wid, others as CFArray) }
    }

    /// `NSApp.activate`, except in test mode.
    static func activate() {
        guard !isOn else { return }
        NSApp.activate(ignoringOtherApps: true)
    }

    /// Orders a window front. In test mode it goes in invisible and click-through, moves to the
    /// test desktop, and only shows once it has stayed there and nowhere else. WindowServer can
    /// file a newly ordered window on the active desktop a moment later, so the check repeats,
    /// and a watchdog keeps every visible window on the test desktop for the life of the app.
    static func show(_ window: NSWindow, key: Bool = true) {
        guard let target else {
            if key { window.makeKeyAndOrderFront(nil) } else { window.orderFrontRegardless() }
            return
        }
        window.collectionBehavior.remove([.canJoinAllSpaces, .moveToActiveSpace])
        window.collectionBehavior.insert(.managed)
        hide(window)
        window.orderFrontRegardless()
        settle(window, target: target, attempt: 0, streak: 0)
        startWatchdog(target: target)
    }

    private static var revealed: [ObjectIdentifier: (alpha: CGFloat, ignoresMouse: Bool)] = [:]

    private static func hide(_ window: NSWindow) {
        let id = ObjectIdentifier(window)
        if revealed[id] == nil {
            revealed[id] = (window.alphaValue == 0 ? 1 : window.alphaValue, window.ignoresMouseEvents)
        }
        window.alphaValue = 0
        window.ignoresMouseEvents = true
    }

    private static func reveal(_ window: NSWindow) {
        guard let saved = revealed.removeValue(forKey: ObjectIdentifier(window)) else { return }
        window.alphaValue = saved.alpha
        window.ignoresMouseEvents = saved.ignoresMouse
    }

    /// Moves the window, then waits for three checks in a row on the target before showing it.
    private static func settle(_ window: NSWindow, target: UInt64, attempt: Int, streak: Int) {
        guard window.isVisible else { return }
        move(window, to: target)
        let onTarget = spaces(of: window) == [target]
        let next = onTarget ? streak + 1 : 0
        if next >= 3 {
            reveal(window)
            return
        }
        guard attempt < 40 else {
            window.orderOut(nil)
            NSLog("DevSpace: couldn't keep window %d on space %llu; hid it", window.windowNumber, target)
            return
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) {
            settle(window, target: target, attempt: attempt + 1, streak: next)
        }
    }

    private static var watchdog: Timer?

    private static func startWatchdog(target: UInt64) {
        guard watchdog == nil else { return }
        watchdog = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { _ in
            MainActor.assumeIsolated {
                for window in NSApp.windows where window.isVisible && window.alphaValue > 0 {
                    guard spaces(of: window) != [target] else { continue }
                    NSLog("DevSpace: window %d drifted to %@; moving it back", window.windowNumber, spaces(of: window).description)
                    hide(window)
                    settle(window, target: target, attempt: 0, streak: 0)
                }
            }
        }
    }
}
