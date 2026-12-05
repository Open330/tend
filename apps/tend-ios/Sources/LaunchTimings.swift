// Launch timings for the hosted lost-reply test (`-TendLaunchTimings`).
//
// XCUIApplication.launch() also waits for XCTest's automation session and
// for the app to idle. On a hosted simulator that wait alone has taken
// 49 s while the app had drawn the receipt long before. With this launch
// argument the app measures itself from its own process start: "ready" is
// Your turn's first answer, and a marked element records when it first
// appeared in the state its caller names (one decision's card; that
// decision's receipt once it says Recorded earlier). The element carries
// its own mark and "ready" as its accessibility value, so the test times
// the app and XCTest separately.
// Without the argument, and in any release build, nothing is recorded and
// no view changes.
import Darwin
import Foundation
import SwiftUI

@MainActor
@Observable
final class LaunchTimings {
    static let shared = LaunchTimings()
    /// Debug builds only: a release build ignores the argument.
    #if DEBUG
    nonisolated static let enabled = ProcessInfo.processInfo.arguments.contains("-TendLaunchTimings")
    #else
    nonisolated static let enabled = false
    #endif

    @ObservationIgnored private let start: Date? = LaunchTimings.enabled ? LaunchTimings.processStart() : nil
    private(set) var marks: [String: Double] = [:]

    /// Seconds from process start to the first `name`; later ones are ignored.
    func mark(_ name: String) {
        guard let start, marks[name] == nil else { return }
        marks[name] = Date().timeIntervalSince(start)
    }

    /// "card=1.234;ready=0.981": this element's own mark (`key`, shown as
    /// `name`) and "ready", each once recorded.
    func value(_ name: String, key: String) -> String {
        [(name, marks[key]), ("ready", marks["ready"])]
            .compactMap { label, seconds in seconds.map { "\(label)=\(String(format: "%.3f", $0))" } }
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
    /// Under `-TendLaunchTimings`: record `name` for `id` when this first
    /// appears with `active` true, and carry that mark and "ready" as this
    /// element's accessibility value.
    @ViewBuilder
    func launchTiming(_ name: String, for id: String, when active: Bool = true) -> some View {
        if LaunchTimings.enabled {
            modifier(LaunchTimingMark(name: name, key: name + ":" + id, active: active))
        } else {
            self
        }
    }
}

private struct LaunchTimingMark: ViewModifier {
    let name: String
    let key: String
    let active: Bool

    func body(content: Content) -> some View {
        content
            .onChange(of: active, initial: true) { _, now in
                if now { LaunchTimings.shared.mark(key) }
            }
            .accessibilityValue(LaunchTimings.shared.value(name, key: key))
    }
}
