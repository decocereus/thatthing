import ThatThingCaptureKit
import Observation
import SwiftUI
import UIKit

final class ShareViewController: UIViewController {
    private let model = ShareModel()

    override func viewDidLoad() {
        super.viewDidLoad()
        model.finish = { [weak self] saved in
            guard let context = self?.extensionContext else { return }
            if saved {
                context.completeRequest(returningItems: nil)
            } else {
                context.cancelRequest(withError: CocoaError(.userCancelled))
            }
        }
        let host = UIHostingController(rootView: ShareView(model: model))
        addChild(host)
        host.view.frame = view.bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(host.view)
        host.didMove(toParent: self)

        let providers = (extensionContext?.inputItems as? [NSExtensionItem] ?? []).flatMap { $0.attachments ?? [] }
        Task { await model.load(providers) }
    }
}

@MainActor
@Observable
final class ShareModel {
    enum Phase: Equatable {
        case loading
        case ready
        case saving
        case saved(String)
        case failed(String)
    }

    var payload = SharedPayload()
    var intent = ""
    var phase = Phase.loading
    var finish: (Bool) -> Void = { _ in }

    func load(_ providers: [NSItemProvider]) async {
        payload = await SharedItemLoader.load(from: providers)
        phase = payload.isEmpty ? .failed("Nothing That Thing can save was shared.") : .ready
    }

    func removeImage() {
        payload.imagePNG = nil
    }

    func save() {
        let draft = CaptureDraft.fromShared(payload, intent: intent)
        phase = .saving
        Task {
            let outcome = await Task.detached(priority: .userInitiated) { () -> Result<EnqueueResult, Error> in
                Result {
                    let queue = try CaptureQueue.shared()
                    let result = try queue.enqueue(draft)
                    _ = try? SyncFolderSettings().withFolder { CaptureSync.flush(queue, to: FolderExporter(destination: $0)) }
                    return result
                }
            }.value
            switch outcome {
            case .success(.duplicate):
                phase = .saved("Already in That Thing")
            case .success:
                phase = .saved("Saved to That Thing")
            case .failure(let error):
                phase = .failed(error.localizedDescription)
                return
            }
            try? await Task.sleep(for: .milliseconds(700))
            finish(true)
        }
    }
}
