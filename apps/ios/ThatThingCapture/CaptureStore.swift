import ThatThingCaptureKit
import Foundation
import Observation

@MainActor
@Observable
final class CaptureStore {
    private(set) var pending: [CaptureEnvelope] = []
    private(set) var isSyncing = false
    private(set) var syncEnabled = false
    private(set) var folderName: String?
    private(set) var lastSync: Date?
    private(set) var lastError: String?
    private(set) var queueError: String?
    var notice: String?

    private let queue: CaptureQueue?

    init() {
        do {
            queue = try CaptureQueue.shared()
        } catch {
            queue = nil
            queueError = error.localizedDescription
        }
        reload()
    }

    func reload() {
        let settings = SyncFolderSettings()
        syncEnabled = settings.isEnabled
        folderName = settings.folderName
        lastSync = settings.lastSync
        lastError = settings.lastError
        guard let queue else { return }
        do {
            pending = try queue.pending().reversed()
        } catch {
            queueError = error.localizedDescription
        }
    }

    @discardableResult
    func save(_ draft: CaptureDraft) -> Bool {
        guard let queue else { return false }
        do {
            switch try queue.enqueue(draft) {
            case .queued: notice = syncEnabled ? "Saved. Sending to your Mac." : "Saved on this iPhone."
            case .merged: notice = "Updated the waiting capture with your new note."
            case .duplicate: notice = "Already saved."
            }
        } catch {
            notice = error.localizedDescription
            return false
        }
        reload()
        Task { await sync() }
        return true
    }

    func discard(_ envelope: CaptureEnvelope) {
        try? queue?.discard(id: envelope.id)
        reload()
    }

    func enableSync(folder: URL) {
        do {
            try SyncFolderSettings().enable(folder: folder)
        } catch {
            lastError = error.localizedDescription
            return
        }
        reload()
        Task { await sync() }
    }

    func disableSync() {
        SyncFolderSettings().disable()
        reload()
    }

    func sync() async {
        guard let queue, syncEnabled, !isSyncing else { return }
        isSyncing = true
        await Self.deliver(queue)
        isSyncing = false
        reload()
    }

    nonisolated static func deliver(_ queue: CaptureQueue) async {
        await Task.detached(priority: .utility) {
            _ = SyncFolderSettings().sync(queue)
        }.value
    }
}
