import BackgroundTasks
import ThatThingCaptureKit
import SwiftUI

@main
struct ThatThingCaptureApp: App {
    nonisolated static let refreshTaskID = "app.thatthing.capture.sync"

    @Environment(\.scenePhase) private var scenePhase
    @State private var store = CaptureStore()

    var body: some Scene {
        WindowGroup {
            ContentView(store: store)
                .tint(.primary)
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active:
                store.reload()
                Task { await store.sync() }
            case .background:
                Self.scheduleRefresh()
            default:
                break
            }
        }
        .backgroundTask(.appRefresh(Self.refreshTaskID)) {
            if let queue = try? CaptureQueue.shared(), queue.pendingCount() > 0 {
                await CaptureStore.deliver(queue)
            }
            Self.scheduleRefresh()
        }
    }

    nonisolated static func scheduleRefresh() {
        let request = BGAppRefreshTaskRequest(identifier: refreshTaskID)
        request.earliestBeginDate = Date(timeIntervalSinceNow: 15 * 60)
        try? BGTaskScheduler.shared.submit(request)
    }
}
