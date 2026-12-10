// Local notifications for Settings → Notifications: a helper asks
// something or finished while Tend Chat is in the background. Tapping one
// opens that helper's thread. Only while the app runs; nothing is pushed
// from a server.
import Foundation
import UserNotifications
#if canImport(UIKit)
import UIKit
#else
import AppKit
#endif

@MainActor
enum Notifier {
    /// Called with a helper's id when its notification is tapped.
    static var open: ((String) -> Void)?
    private static let router = Router()

    /// Routes taps; call once at launch.
    static func start(open: @escaping (String) -> Void) {
        self.open = open
        UNUserNotificationCenter.current().delegate = router
    }

    /// Asks once, when the person turns a notification on in Settings.
    static func requestPermission() async -> Bool {
        (try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])) ?? false
    }

    static func post(id: String, helperID: String, title: String, body: String) {
        #if canImport(UIKit)
        guard UIApplication.shared.applicationState != .active else { return }
        #else
        guard !NSApplication.shared.isActive else { return }
        #endif
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = String(body.prefix(180))
        content.sound = .default
        content.threadIdentifier = helperID
        content.userInfo = ["helper": helperID]
        UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: id, content: content, trigger: nil))
    }

    private final class Router: NSObject, UNUserNotificationCenterDelegate, @unchecked Sendable {
        func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
            guard let helper = response.notification.request.content.userInfo["helper"] as? String else { return }
            await MainActor.run { Notifier.open?(helper) }
        }

        func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
            [.banner, .sound]
        }
    }
}
