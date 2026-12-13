import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Turns any image the system can decode (HEIC, JPEG, PNG, screenshots) into an upright, bounded PNG.
public enum ImageNormalizer {
    public static let defaultMaxPixelSize = 2048
    public static let maxPNGBytes = 6 * 1024 * 1024

    public static func png(from data: Data, maxPixelSize: Int = defaultMaxPixelSize) -> Data? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil), CGImageSourceGetCount(source) > 0 else {
            return nil
        }
        var limit = maxPixelSize
        while limit >= 256 {
            guard let png = render(source, maxPixelSize: limit) else { return nil }
            if png.count <= maxPNGBytes { return png }
            limit = limit * 3 / 4
        }
        return nil
    }

    private static func render(_ source: CGImageSource, maxPixelSize: Int) -> Data? {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixelSize,
        ]
        guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else { return nil }
        let output = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(output, UTType.png.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(destination, image, nil)
        guard CGImageDestinationFinalize(destination) else { return nil }
        return output as Data
    }
}
