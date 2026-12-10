#if os(macOS)
import AppKit
import SwiftUI

/// A local, repeatable workload. The fixture lives outside the real archive.
@MainActor
enum ChatPerformanceBench {
    private static let clock = ContinuousClock()
    private static let size = CGSize(width: 460, height: 760)
    private static var counts: [String: Int]?
    private static var durations: [String: Double] = [:]

    static var measuring: Bool { counts != nil }

    static func measure(_ name: String, since start: ContinuousClock.Instant) {
        durations[name, default: 0] += milliseconds(start.duration(to: clock.now))
    }

    static func count(_ name: String) {
        counts?[name, default: 0] += 1
    }

    static func prepare(in folder: URL) async throws {
        let now = Date()
        let hosts: [[String: Any]] = (0..<4).map { host in
            let agents: [[String: Any]] = (0..<12).map { index in
                let number = host * 12 + index
                let timestamp = DemoFleet.iso(now.addingTimeInterval(-Double(number + 1) * 60))
                return [
                    "agent_session_id": "helper-\(number)", "kind": "codex", "pane": "%\(number)",
                    // Three tmux sessions per computer, four windows each.
                    "tmux_session": "work-\(index / 4)",
                    "cwd": "/work/project-\(host)", "ai_title": "Benchmark helper \(number)",
                    "state": index.isMultiple(of: 3) ? "working" : "idle",
                    "last_prompt": "Check the release results for batch \(number).",
                    "last_response": "Verified the **release checks** and recorded the results.",
                    "recap": "Compared the latest build and reviewed the changes for this batch.",
                    "state_entered_at": timestamp, "last_activity_at": timestamp, "last_response_at": timestamp,
                ]
            }
            return ["alias": "bench-\(host)", "local": false, "state": "online", "remote": ["agents": agents]]
        }
        let data = try JSONSerialization.data(withJSONObject: ["hosts": hosts, "version": DemoFleet.version])
        let fleet = try JSONDecoder().decode(WireFleet.self, from: data)
        let helpers = FleetFeed.helpers(fleet, now: now)
        let messages = (0..<ChatArchive.limit).map { index -> ChatMessage in
            let helper = helpers[index.isMultiple(of: 3) ? 0 : index % helpers.count]
            let at = now.addingTimeInterval(Double(index - ChatArchive.limit) * 60)
            let url = URL(string: "https://github.com/example/benchmark/pull/\(index + 1)")!
            let attachments = [
                Attachment(.pullRequest(url, repo: "example/benchmark", number: index + 1)),
                Attachment(.terminal(helperID: helper.id, text: "Build \(index)\n214 tests passed\nNo regressions found", at: at)),
            ]
            if index.isMultiple(of: 8) {
                return ChatMessage(id: "bench-\(index)", author: .me, text: "Review the next batch \(index).", at: at,
                                   thread: helper.id, recipients: [helper.id], delivery: [helper.id: .delivered])
            }
            if index.isMultiple(of: 19) {
                return ChatMessage(id: "bench-\(index)", author: .helper(helper.id), text: "How should I ship batch \(index)?", at: at,
                                   kind: .question(options: ["Behind a flag", "Wait for review"]), thread: helper.id)
            }
            return ChatMessage(id: "bench-\(index)", author: .helper(helper.id),
                               text: "Batch \(index) passed the **release checks**. See the pull request and terminal output for details.",
                               at: at, attachments: index.isMultiple(of: 2) ? attachments : [], thread: helper.id)
        }
        let archive = ChatArchive(folder: folder)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try data.write(to: folder.appending(path: "fleet.json"))
        await archive.save(.init(savedAt: now, messages: messages, helpers: helpers,
                                 computers: FleetFeed.computers(fleet), sentTexts: [:], demo: data,
                                 language: ChatStore.language), "demo")
        guard archive.load("demo")?.messages.count == ChatArchive.limit else { throw CocoaError(.fileWriteUnknown) }
    }

    static func run(in folder: URL, launchedAt: TimeInterval?) async throws {
        let start = clock.now
        counts = [:]
        let store = ChatStore(prefs: .ephemeral(), archive: ChatArchive(folder: folder))
        let restore = clock.now
        store.startDemo()
        let restoreMS = milliseconds(restore.duration(to: clock.now))
        let hosting = NSHostingView(rootView: RootView().environment(store).tendPreferences(store.prefs)
            .frame(width: size.width, height: size.height))
        let window = NSWindow(contentRect: CGRect(origin: CGPoint(x: 40, y: 70), size: size),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        defer {
            window.orderOut(nil)
            counts = nil
        }
        window.contentView = hosting
        window.orderFrontRegardless()
        layout(hosting, in: window)
        let startupMS = milliseconds(start.duration(to: clock.now))
        let launchMS = launchedAt.map { String(format: "%.2f ms", (Date().timeIntervalSince1970 - $0) * 1_000) } ?? "n/a"
        guard store.messages.count == ChatArchive.limit, store.helpers.count == 48 else { throw BenchError.fixture }
        print(String(format: "startup host/layout %.2f ms  launch/layout %@  restore %.2f ms  computers %d  helpers %d  messages %d",
                     startupMS, launchMS, restoreMS, store.computers.count, store.helpers.count, store.messages.count))
        try await Task.sleep(for: .milliseconds(850))
        reportCounts("startup")

        guard let horizontal = scrollViews(in: hosting).first(where: { $0.documentVisibleRect.width < ($0.documentView?.bounds.width ?? 0) })
        else { throw BenchError.scrollView }
        let rooms = store.rooms
        for index in 0..<4 {
            let target = index.isMultiple(of: 2) ? rooms[11] : ChatPager.tend
            let from = horizontal.documentVisibleRect.minX
            let cpu = cpuSeconds()
            let began = clock.now
            store.openRequest = target
            let result = try await sampleFrames(54, hosting: hosting, window: window)
            let to = horizontal.documentVisibleRect.minX
            guard abs(to - from) > size.width else { throw BenchError.noMovement("jump", from, to) }
            report("jump", began: began, cpu: cpu, frames: result, from: from, to: to)
        }

        for index in 0..<4 {
            let from = horizontal.documentVisibleRect.minX
            let cpu = cpuSeconds()
            let began = clock.now
            let gesture = try await scroll(dx: index.isMultiple(of: 2) ? size.width : -size.width, dy: 0, in: horizontal, hosting: hosting, window: window)
            let result = gesture + (try await sampleFrames(36, hosting: hosting, window: window))
            let to = horizontal.documentVisibleRect.minX
            guard abs(to - from) > size.width / 2 else { throw BenchError.noMovement("swipe", from, to) }
            report("swipe", began: began, cpu: cpu, frames: result, from: from, to: to)
        }

        guard let vertical = scrollViews(in: hosting).max(by: {
            ($0.documentView?.bounds.height ?? 0) < ($1.documentView?.bounds.height ?? 0)
        }), (vertical.documentView?.bounds.height ?? 0) > 10_000 else { throw BenchError.scrollView }
        for index in 0..<4 {
            let from = vertical.documentVisibleRect.minY
            let cpu = cpuSeconds()
            let began = clock.now
            let gesture = try await scroll(dx: 0, dy: index.isMultiple(of: 2) ? -1_050 : 1_050, in: vertical, hosting: hosting, window: window)
            let result = gesture + (try await sampleFrames(36, hosting: hosting, window: window))
            let to = vertical.documentVisibleRect.minY
            guard abs(to - from) > 300 else { throw BenchError.noMovement("vertical", from, to) }
            report("vertical", began: began, cpu: cpu, frames: result, from: from, to: to)
        }

        let data = try Data(contentsOf: folder.appending(path: "fleet.json"))
        let fleet = try JSONDecoder().decode(WireFleet.self, from: data)
        guard var changed = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              var hosts = changed["hosts"] as? [[String: Any]], hosts.count == 4,
              var remote = hosts[3]["remote"] as? [String: Any],
              var agents = remote["agents"] as? [[String: Any]], agents.count == 12 else {
            throw BenchError.fixture
        }
        agents[11]["recap"] = "Latest release checks reviewed again."
        remote["agents"] = agents
        hosts[3]["remote"] = remote
        changed["hosts"] = hosts
        let changedFleet = try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: changed))
        for changed in [false, true] {
            var times: [Double] = []
            for index in 0..<24 {
                let began = clock.now
                store.applyBenchmarkFleet(changed && index.isMultiple(of: 2) ? changedFleet : fleet)
                times.append(milliseconds(began.duration(to: clock.now)))
                try await Task.sleep(for: .milliseconds(35))
            }
            print(String(format: "poll %@ main median %.3f ms p95 %.3f ms", changed ? "one recap changed" : "unchanged",
                         percentile(times, 0.5), percentile(times, 0.95)))
            reportCounts(changed ? "poll-changed" : "poll-unchanged")
        }

        let before = BlobPainter.paints
        let idleStart = clock.now
        let idleCPU = cpuSeconds()
        try await Task.sleep(for: .seconds(5))
        let elapsed = milliseconds(idleStart.duration(to: clock.now)) / 1_000
        print(String(format: "idle cpu %.2f%%  avatar paints/s %.1f", (cpuSeconds() - idleCPU) / elapsed * 100,
                     Double(BlobPainter.paints - before) / elapsed))
        reportCounts("idle")
    }

    private static func layout(_ hosting: NSView, in window: NSWindow) {
        hosting.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
    }

    private static func scrollViews(in view: NSView) -> [NSScrollView] {
        ((view as? NSScrollView).map { [$0] } ?? []) + view.subviews.flatMap(scrollViews)
    }

    /// Replays the content displacement of a one-page swipe or a vertical scroll.
    /// Moving the clip view keeps the workload local and independent of HID permissions.
    private static func scroll(dx: CGFloat, dy: CGFloat, in scrollView: NSScrollView,
                               hosting: NSView, window: NSWindow) async throws -> [Double] {
        let clip = scrollView.contentView
        let origin = clip.bounds.origin
        var times: [Double] = []
        for step in 1...20 {
            let began = clock.now
            let progress = CGFloat(step) / 20
            let point = CGPoint(x: origin.x + dx * progress, y: origin.y + dy * progress)
            clip.scroll(to: point)
            scrollView.reflectScrolledClipView(clip)
            try await clock.sleep(until: began.advanced(by: .milliseconds(16)))
            layout(hosting, in: window)
            times.append(milliseconds(began.duration(to: clock.now)))
        }
        return times
    }

    /// Main-loop timing at a requested 60 Hz, including window layout/display.
    private static func sampleFrames(_ count: Int, hosting: NSView, window: NSWindow) async throws -> [Double] {
        var times: [Double] = []
        for _ in 0..<count {
            let began = clock.now
            try await clock.sleep(until: began.advanced(by: .milliseconds(16)))
            layout(hosting, in: window)
            times.append(milliseconds(began.duration(to: clock.now)))
        }
        return times
    }

    private static func report(_ name: String, began: ContinuousClock.Instant, cpu: Double,
                               frames: [Double], from: CGFloat, to: CGFloat) {
        print(String(format: "%@ process CPU %.2f ms  main-loop p95 %.2f ms  samples > 24 ms %d/%d  offset %.0f → %.0f  elapsed %.0f ms",
                     name, (cpuSeconds() - cpu) * 1_000, percentile(frames, 0.95), frames.count { $0 > 24 },
                     frames.count, from, to, milliseconds(began.duration(to: clock.now))))
        reportCounts(name)
    }

    private static func reportCounts(_ phase: String) {
        let values = (counts ?? [:]).sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }
        print("\(phase) counts \(values.joined(separator: " "))")
        if !durations.isEmpty {
            let times = durations.sorted { $0.key < $1.key }.map { "\($0.key)=\(String(format: "%.2f", $0.value))" }
            print("\(phase) work ms \(times.joined(separator: " "))")
            durations = [:]
        }
        counts = [:]
    }

    private static func percentile(_ values: [Double], _ fraction: Double) -> Double {
        values.sorted()[Int(ceil(Double(values.count) * fraction)) - 1]
    }

    private static func milliseconds(_ duration: Duration) -> Double {
        let parts = duration.components
        return Double(parts.seconds) * 1_000 + Double(parts.attoseconds) / 1e15
    }

    private static func cpuSeconds() -> Double {
        var usage = rusage()
        getrusage(RUSAGE_SELF, &usage)
        return Double(usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) + Double(usage.ru_utime.tv_usec + usage.ru_stime.tv_usec) / 1_000_000
    }

    private enum BenchError: Error {
        case fixture, scrollView
        case noMovement(String, CGFloat, CGFloat)
    }
}
#endif
