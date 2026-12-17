import ThatThingCaptureKit
import SwiftUI

struct ShareView: View {
    @Bindable var model: ShareModel
    @FocusState private var intentFocused: Bool

    var body: some View {
        NavigationStack {
            Group {
                switch model.phase {
                case .loading:
                    ProgressView()
                case .saved(let message):
                    Label(message, systemImage: "checkmark")
                        .font(.headline)
                case .ready, .saving, .failed:
                    form
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .navigationTitle("That Thing")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { model.finish(false) }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { model.save() }
                        .fontWeight(.semibold)
                        .disabled(model.phase != .ready || model.payload.isEmpty)
                }
            }
        }
        .tint(.primary)
    }

    private var form: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                preview
                Divider()
                TextField("Why does it matter?", text: $model.intent, axis: .vertical)
                    .font(.title3)
                    .lineLimit(2...6)
                    .focused($intentFocused)
                if case .failed(let message) = model.phase {
                    Text(message)
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
            }
            .padding(20)
        }
        .onAppear { intentFocused = true }
    }

    @ViewBuilder
    private var preview: some View {
        if let url = model.payload.url {
            VStack(alignment: .leading, spacing: 4) {
                Text(model.payload.text ?? url.host() ?? url.absoluteString)
                    .font(.headline)
                    .lineLimit(3)
                Text(url.absoluteString)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        } else if let text = model.payload.text {
            Text(text)
                .lineLimit(8)
        }
        if let png = model.payload.imagePNG, let image = UIImage(data: png) {
            ZStack(alignment: .topTrailing) {
                Image(uiImage: image)
                    .resizable()
                    .scaledToFit()
                    .frame(maxHeight: 220)
                    .clipShape(RoundedRectangle(cornerRadius: 6))
                Button {
                    model.removeImage()
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, .black.opacity(0.6))
                        .font(.title3)
                }
                .padding(6)
                .accessibilityLabel("Remove image")
            }
        }
    }
}
