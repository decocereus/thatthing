import Foundation

/// Cross-process exclusive lock so the app and the share extension never edit the queue at the same time.
struct FileLock: Sendable {
    let url: URL

    func withLock<T>(_ body: () throws -> T) throws -> T {
        let descriptor = open(url.path, O_RDWR | O_CREAT | O_CLOEXEC, 0o644)
        guard descriptor >= 0 else { throw CaptureQueueError.lockUnavailable(errno) }
        defer { close(descriptor) }
        guard flock(descriptor, LOCK_EX) == 0 else { throw CaptureQueueError.lockUnavailable(errno) }
        defer { flock(descriptor, LOCK_UN) }
        return try body()
    }
}
