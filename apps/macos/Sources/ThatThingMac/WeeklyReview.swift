import AppKit
@preconcurrency import UserNotifications

/// The Sunday review reminder. One repeating local notification, Sunday at 10:00.
@MainActor
enum WeeklyReview {
    static let enabledKey = "weeklyReviewEnabled"
    nonisolated static let requestID = "thatthing.weekly-review"

    static var isEnabled: Bool {
        UserDefaults.standard.object(forKey: enabledKey) as? Bool ?? true
    }

    /// Called when the person clicks the reminder.
    static var onOpen: () -> Void = {}

    /// Debug `swift build` binaries and snapshot runs have no bundle identifier, and
    /// UNUserNotificationCenter crashes without one. DevSpace runs must not schedule anything.
    static var canUseNotifications: Bool {
        let env = ProcessInfo.processInfo.environment
        return Bundle.main.bundleURL.pathExtension == "app"
            && Bundle.main.bundleIdentifier?.isEmpty == false
            && !DevSpace.isOn
            && env["THATTHING_DEV_SNAPSHOT_DIR"] == nil
    }

    nonisolated static var trigger: DateComponents {
        var components = DateComponents()
        components.weekday = 1
        components.hour = 10
        components.minute = 0
        return components
    }

    static func set(enabled: Bool) {
        UserDefaults.standard.set(enabled, forKey: enabledKey)
        apply()
    }

    /// Schedules or removes the reminder to match the stored setting. Asks for notification
    /// permission only when scheduling, so the prompt shows up right after the person chose it.
    static func apply() {
        guard canUseNotifications else { return }
        let center = UNUserNotificationCenter.current()
        guard isEnabled else {
            center.removePendingNotificationRequests(withIdentifiers: [requestID])
            return
        }
        center.requestAuthorization(options: [.alert, .sound]) { granted, error in
            if let error {
                Diagnostics.log("weekly_review_auth_failed", level: "warn", fields: ["error": error.localizedDescription])
            }
            guard granted else { return }
            let content = UNMutableNotificationContent()
            content.title = "Your weekly review"
            content.body = "Add reasons to new saves and tidy the Inbox. Five minutes."
            let request = UNNotificationRequest(
                identifier: requestID, content: content,
                trigger: UNCalendarNotificationTrigger(dateMatching: trigger, repeats: true))
            UNUserNotificationCenter.current().add(request) { error in
                if let error {
                    Diagnostics.log("weekly_review_schedule_failed", level: "warn", fields: ["error": error.localizedDescription])
                }
            }
        }
    }

    /// Routes clicks on the reminder to `onOpen`. Call once at launch.
    static func installDelegate() {
        guard canUseNotifications else { return }
        UNUserNotificationCenter.current().delegate = NotificationRouter.shared
    }
}

private final class NotificationRouter: NSObject, UNUserNotificationCenterDelegate {
    static let shared = NotificationRouter()

    func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let isReview = response.notification.request.identifier == WeeklyReview.requestID
        Task { @MainActor in
            if isReview { WeeklyReview.onOpen() }
            completionHandler()
        }
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner])
    }
}
