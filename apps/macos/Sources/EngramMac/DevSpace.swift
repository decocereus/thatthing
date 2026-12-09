import AppKit
import Darwin

/// Dev-only test mode, on when `ENGRAM_DEV_SPACE=<managed space id>` is set.
/// Every window is placed on that desktop, and the app never activates, shows a Dock icon,
/// adds a menu bar item or registers global shortcuts, so test runs leave the
/// desktop in use alone. Resolves CoreGraphics Space symbols lazily at runtime via `dlsym`
/// so the shipped binary has zero link-time private API imports and degrades safely if absent.
enum DevSpace {
    private typealias CID = UInt32
    private typealias MainConnectionFn = @convention(c) () -> CID
    private typealias AddWindowsFn = @convention(c) (CID, CFArray, CFArray) -> Void
    private typealias RemoveWindowsFn = @convention(c) (CID, CFArray, CFArray) -> Void
    private typealias CopySpacesFn = @convention(c) (CID, Int32, CFArray) -> Unmanaged<CFArray>?

    private struct SpaceAPI {
        let mainConnection: MainConnectionFn
        let add: AddWindowsFn
        let remove: RemoveWindowsFn
        let copySpaces: CopySpacesFn

        static let loaded: SpaceAPI? = {
            guard let handle = dlopen(nil, RTLD_LAZY) else { return nil }
            guard
                let pMain = dlsym(handle, "CGSMainConnectionID"),
                let pAdd = dlsym(handle, "CGSAddWindowsToSpaces"),
                let pRem = dlsym(handle, "CGSRemoveWindowsFromSpaces"),
                let pCopy = dlsym(handle, "CGSCopySpacesForWindows")
            else {
                return nil
            }
            return SpaceAPI(
                mainConnection: unsafeBitCast(pMain, to: MainConnectionFn.self),
                add: unsafeBitCast(pAdd, to: AddWindowsFn.self),
                remove: unsafeBitCast(pRem, to: RemoveWindowsFn.self),
                copySpaces: unsafeBitCast(pCopy, to: CopySpacesFn.self)
            )
        }()
    }

    static let target: UInt64? = ProcessInfo.processInfo.environment["ENGRAM_DEV_SPACE"].flatMap(UInt64.init)
    static var isOn: Bool { target != nil }

    private static func spaces(of window: NSWindow) -> [UInt64] {
        guard let api = SpaceAPI.loaded,
              let raw = api.copySpaces(api.mainConnection(), 0x7, [window.windowNumber] as CFArray)?.takeRetainedValue()
        else { return [] }
        return (raw as? [NSNumber])?.map(\.uint64Value) ?? []
    }

    /// Moves an ordered-in window to the test desktop and off every other one.
    private static func move(_ window: NSWindow, to target: UInt64) {
        guard let api = SpaceAPI.loaded else { return }
        let cid = api.mainConnection()
        let wid = [window.windowNumber] as CFArray
        api.add(cid, wid, [target] as CFArray)
        let others = spaces(of: window).filter { $0 != target }
        if !others.isEmpty { api.remove(cid, wid, others as CFArray) }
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
        guard SpaceAPI.loaded != nil else {
            window.orderOut(nil)
            NSLog("DevSpace: CGS space symbols unavailable; keeping window %d hidden", window.windowNumber)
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
