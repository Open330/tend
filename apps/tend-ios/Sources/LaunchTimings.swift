// Launch timings for the hosted lost-reply test (`-TendLaunchTimings`).
//
// XCUIApplication.launch() also waits for XCTest's automation session and
// for the app to idle. On a hosted simulator that wait alone has taken
// 49 s while the app had drawn the receipt long before. With this launch
// argument the app measures itself from its own process start ("ready": Your
// turn's first answer; "card", "receipt": when each first appeared). An
// element marked with `launchTiming` carries every mark as its
// accessibility value, so the test can time the app and XCTest separately.
// Without the argument nothing is recorded and no view changes.
import Darwin
import Foundation
import SwiftUI

@MainActor
@Observable
final class LaunchTimings {
    static let shared = LaunchTimings()
    nonisolated static let enabled = ProcessInfo.processInfo.arguments.contains("-TendLaunchTimings")

    @ObservationIgnored private let start: Date? = LaunchTimings.enabled ? LaunchTimings.processStart() : nil
    private(set) var marks: [String: Double] = [:]

    /// Seconds from process start to the first `name`; later ones are ignored.
    func mark(_ name: String) {
        guard let start, marks[name] == nil else { return }
        marks[name] = Date().timeIntervalSince(start)
    }

    /// "card=1.234;ready=0.981", sorted by name.
    var value: String {
        marks.sorted { $0.key < $1.key }
            .map { "\($0.key)=\(String(format: "%.3f", $0.value))" }
            .joined(separator: ";")
    }

    private static func processStart() -> Date? {
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
        guard sysctl(&mib, u_int(mib.count), &info, &size, nil, 0) == 0 else { return nil }
        let started = info.kp_proc.p_un.__p_starttime
        return Date(timeIntervalSince1970: TimeInterval(started.tv_sec) + TimeInterval(started.tv_usec) / 1_000_000)
    }
}

extension View {
    /// Under `-TendLaunchTimings`: mark `name` when this first appears and
    /// carry every mark as this element's accessibility value.
    @ViewBuilder
    func launchTiming(_ name: String) -> some View {
        if LaunchTimings.enabled {
            modifier(LaunchTimingMark(name: name))
        } else {
            self
        }
    }
}

private struct LaunchTimingMark: ViewModifier {
    let name: String

    func body(content: Content) -> some View {
        content
            .onAppear { LaunchTimings.shared.mark(name) }
            .accessibilityValue(LaunchTimings.shared.value)
    }
}
