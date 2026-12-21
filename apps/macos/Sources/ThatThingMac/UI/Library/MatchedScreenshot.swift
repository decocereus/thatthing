import SwiftUI

struct MatchedScreenshot: View {
    let url: URL
    let excerpt: String
    @State private var image: NSImage?
    @State private var boxes: [CGRect] = []

    var body: some View {
        Group {
            if let image {
                Image(nsImage: image).resizable().scaledToFit()
                    .overlay {
                        GeometryReader { proxy in
                            ForEach(boxes.indices, id: \.self) { index in
                                let box = boxes[index]
                                RoundedRectangle(cornerRadius: 3)
                                    .fill(Color.yellow.opacity(0.3))
                                    .overlay(RoundedRectangle(cornerRadius: 3).stroke(Color.orange, lineWidth: 1.5))
                                    .frame(width: box.width * proxy.size.width + 4, height: box.height * proxy.size.height + 4)
                                    .position(x: box.midX * proxy.size.width, y: (1 - box.midY) * proxy.size.height)
                            }
                        }
                    }
                    .frame(maxHeight: 320)
                    .accessibilityLabel("Screenshot matching \(excerpt)")
            } else {
                CachedImage(url: url) { Palette.raised }.frame(height: 150)
            }
        }
        .task(id: url.absoluteString + excerpt) {
            image = nil
            boxes = []
            let request = ImageCache.shared.request(for: url)
            guard let (data, _) = try? await URLSession.shared.data(for: request), !Task.isCancelled else { return }
            image = NSImage(data: data)
            let regions = await ScreenshotOCR.matchingBoxes(data, excerpt: excerpt)
            if !Task.isCancelled { boxes = regions }
        }
    }
}
