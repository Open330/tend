#if os(macOS)
import AppKit
import SwiftUI

/// A local, repeatable workload. The fixture lives outside the real archive.
@MainActor
enum ChatPerformanceBench {
    private static let clock = ContinuousClock()
    private static let size = CGSize(width: 1100, height: 760)
    private static var counts: [String: Int]?
    private static var actionStart = 0.0
    private static var actionInstructions: UInt64 = 0

    /// Seconds since this process started, to find an action in a profile.
    private static func sinceLaunch() -> Double {
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
        guard sysctl(&mib, 4, &info, &size, nil, 0) == 0 else { return 0 }
        let start = info.kp_proc.p_un.__p_starttime
        return Date().timeIntervalSince1970 - (Double(start.tv_sec) + Double(start.tv_usec) / 1e6)
    }
    private static var durations: [String: Double] = [:]

    static var measuring: Bool { counts != nil }

    static func measure(_ name: String, since start: ContinuousClock.Instant) {
        durations[name, default: 0] += milliseconds(start.duration(to: clock.now))
    }

    /// A bench is running (its synthetic trackpad events have no window).
    static var running: Bool { counts != nil }

    static func count(_ name: String) {
        counts?[name, default: 0] += 1
    }

    static func prepare(in folder: URL) async throws {
        let now = Date()
        // Default: three tmux sessions of four windows on each of four
        // computers (48 helpers). TEND_CHAT_BENCH_SCALE=real: the shape of
        // a real fleet (207 helpers in 73 sessions, one of 23 windows).
        let real = ProcessInfo.processInfo.environment["TEND_CHAT_BENCH_SCALE"] == "real"
        let sizes = real
            ? [23, 10, 7, 7, 6, 5, 5, 5, 5, 5] + Array(repeating: 4, count: 6) + Array(repeating: 3, count: 15)
                + Array(repeating: 2, count: 17) + Array(repeating: 1, count: 26)
            : Array(repeating: 4, count: 12)
        // Sessions dealt to the computers in turn: (computer, session).
        var placed: [[Int]] = Array(repeating: [], count: 4)
        for (index, size) in sizes.enumerated() {
            placed[index % 4] += Array(repeating: index, count: size)
        }
        var number = -1
        let hosts: [[String: Any]] = (0..<4).map { host in
            let agents: [[String: Any]] = placed[host].enumerated().map { index, session in
                number += 1
                let timestamp = DemoFleet.iso(now.addingTimeInterval(-Double(number + 1) * 60))
                return [
                    "agent_session_id": "helper-\(number)", "kind": "codex", "pane": "%\(number)",
                    "tmux_session": "work-\(session)",
                    "cwd": "/work/project-\(host)", "ai_title": "Benchmark helper \(number)",
                    "state": index.isMultiple(of: 3) ? "working" : "idle",
                    // A real fleet's texts run long (about 1 KB and 3 KB).
                    "last_prompt": real ? String(repeating: "Check the release results for batch \(number). ", count: 24)
                        : "Check the release results for batch \(number).",
                    "last_response": real ? String(repeating: "Verified the **release checks** and recorded the results. ", count: 50)
                        : "Verified the **release checks** and recorded the results.",
                    "recap": "Compared the latest build and reviewed the changes for this batch.",
                    "state_entered_at": timestamp, "last_activity_at": timestamp, "last_response_at": timestamp,
                ]
            }
            return ["alias": "bench-\(host)", "local": false, "state": "online", "remote": ["agents": agents]]
        }
        let data = try JSONSerialization.data(withJSONObject: ["hosts": hosts, "version": DemoFleet.version])
        let fleet = try JSONDecoder().decode(WireFleet.self, from: data)
        let helpers = FleetFeed.helpers(fleet, now: now)
        var messages = (0..<ChatArchive.limit).map { index -> ChatMessage in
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
        if real {
            // A real fleet loses a computer now and then: Tend says so for
            // each of its helpers (here 16 windows of the biggest session),
            // just before the last few messages.
            let session = helpers.first?.session
            let lost = helpers.filter { $0.host == helpers.first?.host && $0.session == session }.prefix(16)
            let first = ChatArchive.limit - 3 - lost.count
            for (offset, helper) in lost.enumerated() {
                let at = now.addingTimeInterval(Double(first - ChatArchive.limit) * 60 + Double(offset))
                messages[first + offset] = ChatMessage(id: "bench-off-\(offset)", line: .lostTouch(host: helper.host, handle: helper.handle),
                                                       at: at, thread: helper.id)
            }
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
            if let observer { CFRunLoopRemoveObserver(CFRunLoopGetMain(), observer, .commonModes) }
            window.orderOut(nil)
            counts = nil
        }
        window.contentView = hosting
        window.orderFrontRegardless()
        layout(hosting, in: window)
        watchRunLoop()
        let startupMS = milliseconds(start.duration(to: clock.now))
        let launchMS = launchedAt.map { String(format: "%.2f ms", (Date().timeIntervalSince1970 - $0) * 1_000) } ?? "n/a"
        let fleetData = try Data(contentsOf: folder.appending(path: "fleet.json"))
        let expected = FleetFeed.helpers(try JSONDecoder().decode(WireFleet.self, from: fleetData)).count
        guard store.messages.count == ChatArchive.limit, store.helpers.count == expected else { throw BenchError.fixture }
        print(String(format: "startup host/layout %.2f ms  launch/layout %@  restore %.2f ms  computers %d  helpers %d  messages %d",
                     startupMS, launchMS, restoreMS, store.computers.count, store.helpers.count, store.messages.count))
        try await Task.sleep(for: .milliseconds(850))
        // Time for a profiler to attach (TEND_CHAT_BENCH_PAUSE=<seconds>).
        if let pause = ProcessInfo.processInfo.environment["TEND_CHAT_BENCH_PAUSE"].flatMap(Double.init) {
            try await Task.sleep(for: .seconds(pause))
        }
        reportCounts("startup")

        // Opening rooms from the list: the busiest session and Tend's room
        // in turn, ending in the busiest one.
        let crews = store.crews
        guard let busiest = store.rooms.max(by: {
            (crews[$0].map { store.messages(in: $0).count } ?? 0) < (crews[$1].map { store.messages(in: $0).count } ?? 0)
        }) else { throw BenchError.fixture }
        // Tend's room is open at launch: an odd count starts with the
        // busiest, so every open is a change and the last is the busiest.
        let opens = repeats("OPENS")
        let shift = opens.isMultiple(of: 2) ? 0 : 1
        for index in 0..<opens {
            let target = (index + shift).isMultiple(of: 2) ? ChatHome.tend : busiest
            let cpu = cpuSeconds()
            busy = []
            actionStart = sinceLaunch()
            actionWall = CFAbsoluteTimeGetCurrent()
            actionInstructions = instructions()
            let began = clock.now
            store.openRequest = target
            let result = try await sampleFrames(54, hosting: hosting, window: window)
            report("open", began: began, cpu: cpu, frames: result, from: 0, to: 0)
        }

        // Swiping between rooms with two fingers: the busiest room to the
        // next and back, as trackpad events (began, changed…, ended).
        store.openRequest = busiest
        try await Task.sleep(for: .milliseconds(800))
        counts = [:]
        for index in 0..<repeats("SWIPES") {
            let cpu = cpuSeconds()
            busy = []
            actionStart = sinceLaunch()
            actionWall = CFAbsoluteTimeGetCurrent()
            actionInstructions = instructions()
            let began = clock.now
            let gesture = try await swipe(dx: index.isMultiple(of: 2) ? -700 : 700, window: window, hosting: hosting)
            let result = gesture + (try await sampleFrames(30, hosting: hosting, window: window))
            report("swipe", began: began, cpu: cpu, frames: result, from: 0, to: 0)
        }

        guard let vertical = scrollViews(in: hosting).max(by: {
            ($0.documentView?.bounds.height ?? 0) < ($1.documentView?.bounds.height ?? 0)
        }), (vertical.documentView?.bounds.height ?? 0) > 5_000 else { throw BenchError.scrollView }
        for index in 0..<repeats("SCROLLS") {
            let from = vertical.documentVisibleRect.minY
            let cpu = cpuSeconds()
            busy = []
            actionStart = sinceLaunch()
            actionWall = CFAbsoluteTimeGetCurrent()
            actionInstructions = instructions()
            let began = clock.now
            let gesture = try await scroll(dx: 0, dy: index.isMultiple(of: 2) ? -1_050 : 1_050, in: vertical, hosting: hosting, window: window)
            let result = gesture + (try await sampleFrames(36, hosting: hosting, window: window))
            let to = vertical.documentVisibleRect.minY
            guard abs(to - from) > 300 else { throw BenchError.noMovement("vertical", from, to) }
            report("vertical", began: began, cpu: cpu, frames: result, from: from, to: to)
        }

        let data = try Data(contentsOf: folder.appending(path: "fleet.json"))
        var decodes: [Double] = []
        for _ in 0..<12 {
            let began = clock.now
            _ = try JSONDecoder().decode(WireFleet.self, from: data)
            decodes.append(milliseconds(began.duration(to: clock.now)))
        }
        print(String(format: "decode fleet (%d KB) median %.2f ms p95 %.2f ms", data.count / 1024, percentile(decodes, 0.5), percentile(decodes, 0.95)))
        let fleet = try JSONDecoder().decode(WireFleet.self, from: data)
        guard var changed = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              var hosts = changed["hosts"] as? [[String: Any]], hosts.count == 4,
              var remote = hosts[3]["remote"] as? [String: Any],
              var agents = remote["agents"] as? [[String: Any]], !agents.isEmpty else {
            throw BenchError.fixture
        }
        agents[agents.count - 1]["recap"] = "Latest release checks reviewed again."
        remote["agents"] = agents
        hosts[3]["remote"] = remote
        changed["hosts"] = hosts
        let changedFleet = try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: changed))
        // For a profiler: changed polls back to back for N seconds.
        if let seconds = ProcessInfo.processInfo.environment["TEND_CHAT_BENCH_POLL_LOOP"].flatMap(Double.init) {
            print("poll loop \(getpid()) for \(seconds) s")
            let end = clock.now.advanced(by: .seconds(seconds))
            var index = 0
            while clock.now < end {
                store.applyBenchmarkFleet(index.isMultiple(of: 2) ? changedFleet : fleet)
                layout(hosting, in: window)
                index += 1
                try await Task.sleep(for: .milliseconds(20))
            }
            print("poll loop done: \(index) polls")
            return
        }
        for changed in [false, true] {
            var times: [Double] = []
            var redraws: [Double] = []
            let pollInstructions = instructions()
            for index in 0..<24 {
                let began = clock.now
                store.applyBenchmarkFleet(changed && index.isMultiple(of: 2) ? changedFleet : fleet)
                times.append(milliseconds(began.duration(to: clock.now)))
                // The window brought up to date with it (list and room).
                let drawn = clock.now
                layout(hosting, in: window)
                redraws.append(milliseconds(drawn.duration(to: clock.now)))
                try await Task.sleep(for: .milliseconds(35))
            }
            print(String(format: "poll %@ main median %.3f ms p95 %.3f ms  redraw median %.2f ms p95 %.2f ms  instr %.1f M per poll", changed ? "one recap changed" : "unchanged",
                         percentile(times, 0.5), percentile(times, 0.95), percentile(redraws, 0.5), percentile(redraws, 0.95),
                         Double(instructions() &- pollInstructions) / 24e6))
            reportCounts(changed ? "poll-changed" : "poll-unchanged")
        }

        // Typing in the busiest room: one character at a time, the window
        // brought up to date after each.
        store.openRequest = busiest
        try await Task.sleep(for: .milliseconds(600))
        counts = [:]
        durations = [:]
        var keys: [Double] = []
        let typed = "Please rebase on main now"
        let typingInstructions = instructions()
        for count in 1...typed.count {
            let began = clock.now
            store.drafts[busiest, default: Draft()].text = String(typed.prefix(count))
            layout(hosting, in: window)
            keys.append(milliseconds(began.duration(to: clock.now)))
            try await Task.sleep(for: .milliseconds(30))
        }
        store.drafts[busiest] = nil
        print(String(format: "typing per key median %.2f ms p95 %.2f ms  instr %.1f M per key", percentile(keys, 0.5), percentile(keys, 0.95),
                     Double(instructions() &- typingInstructions) / Double(typed.count) / 1e6))
        reportCounts("typing")

        // Idle in the busiest room (a working helper's typing bubble
        // moves), in Tend's room (as before 0.7), and in the busiest again.
        for (name, room) in [("idle busiest room", busiest), ("idle tend room", ChatHome.tend), ("idle busiest room again", busiest)] {
            store.openRequest = room
            try await Task.sleep(for: .seconds(1))
            try await idle(name)
        }
    }

    /// Each measured action runs 4 times; TEND_CHAT_BENCH_<OPENS|SWIPES|SCROLLS>
    /// changes that (a profile of one action: the others at 0).
    private static func repeats(_ action: String) -> Int {
        max(0, ProcessInfo.processInfo.environment["TEND_CHAT_BENCH_\(action)"].flatMap(Int.init) ?? 4)
    }

    private static func idle(_ name: String) async throws {
        let before = BlobPainter.paints
        let idleStart = clock.now
        let idleCPU = cpuSeconds()
        try await Task.sleep(for: .seconds(5))
        let elapsed = milliseconds(idleStart.duration(to: clock.now)) / 1_000
        print(String(format: "%@ cpu %.2f%%  avatar paints/s %.1f", name, (cpuSeconds() - idleCPU) / elapsed * 100,
                     Double(BlobPainter.paints - before) / elapsed))
        reportCounts(name)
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
            try await tick(began, hosting: hosting, window: window)
            times.append(milliseconds(began.duration(to: clock.now)))
        }
        return times
    }

    /// A two-finger swipe over the room (right of the list), as the
    /// trackpad sends it: phase began, changed steps, ended.
    private static func swipe(dx: CGFloat, window: NSWindow, hosting: NSView) async throws -> [Double] {
        let frame = window.frame
        let screenHeight = NSScreen.screens.first?.frame.height ?? frame.maxY
        // Global, top-left origin: two thirds across the window, mid height.
        let point = CGPoint(x: frame.minX + frame.width * 0.66, y: screenHeight - frame.midY)
        var times: [Double] = []
        let steps = 14
        for step in 0...steps + 1 {
            let began = clock.now
            let phase: Int64 = step == 0 ? 1 : step <= steps ? 2 : 4
            let delta = step == 0 || step > steps ? 0 : dx / CGFloat(steps)
            guard let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: 0, wheel2: Int32(delta), wheel3: 0) else { throw BenchError.fixture }
            event.location = point
            event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
            event.setIntegerValueField(.scrollWheelEventScrollPhase, value: phase)
            event.setDoubleValueField(.scrollWheelEventPointDeltaAxis2, value: Double(delta))
            event.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2, value: Double(delta))
            event.setIntegerValueField(CGEventField(rawValue: 91)!, value: Int64(window.windowNumber))
            event.setIntegerValueField(CGEventField(rawValue: 92)!, value: Int64(window.windowNumber))
            if let ns = NSEvent(cgEvent: event) { NSApp.postEvent(ns, atStart: false) }
            try await tick(began, hosting: hosting, window: window)
            times.append(milliseconds(began.duration(to: clock.now)))
        }
        return times
    }

    /// Per tick: how late the main actor woke for the 16 ms deadline (other
    /// main-thread work, timer slack) and how long layout and display took.
    private static var lateness: [Double] = []
    private static var work: [Double] = []
    /// Busy main run-loop iterations (after waking until about to sleep): a
    /// stretch over 16.7 ms is a frame the main thread could not make.
    private static var busy: [Double] = []
    private static var woke: CFAbsoluteTime?
    /// TEND_CHAT_BENCH_TRACE_BUSY=1: each busy stretch over 2 ms, as it happens.
    private static let traceBusy = ProcessInfo.processInfo.environment["TEND_CHAT_BENCH_TRACE_BUSY"] == "1"
    private static var actionWall = CFAbsoluteTimeGetCurrent()
    private static var observer: CFRunLoopObserver?

    private static func watchRunLoop() {
        let activities = CFRunLoopActivity.afterWaiting.rawValue | CFRunLoopActivity.beforeWaiting.rawValue
        let observer = CFRunLoopObserverCreateWithHandler(nil, activities, true, CFIndex.max) { _, activity in
            MainActor.assumeIsolated {
                let now = CFAbsoluteTimeGetCurrent()
                if activity == .afterWaiting {
                    woke = now
                } else if let start = woke {
                    busy.append((now - start) * 1_000)
                    if traceBusy, (now - start) * 1_000 > 2 {
                        print(String(format: "  busy %.1f ms at +%.0f ms", (now - start) * 1_000, (now - actionWall) * 1_000))
                    }
                    woke = nil
                }
            }
        }
        CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
        self.observer = observer
    }

    private static func tick(_ began: ContinuousClock.Instant, hosting: NSView, window: NSWindow) async throws {
        let deadline = began.advanced(by: .milliseconds(16))
        try await clock.sleep(until: deadline)
        let woke = clock.now
        lateness.append(milliseconds(deadline.duration(to: woke)))
        layout(hosting, in: window)
        work.append(milliseconds(woke.duration(to: clock.now)))
    }

    /// Main-loop timing at a requested 60 Hz, including window layout/display.
    private static func sampleFrames(_ count: Int, hosting: NSView, window: NSWindow) async throws -> [Double] {
        var times: [Double] = []
        for _ in 0..<count {
            let began = clock.now
            try await tick(began, hosting: hosting, window: window)
            times.append(milliseconds(began.duration(to: clock.now)))
        }
        return times
    }

    private static func report(_ name: String, began: ContinuousClock.Instant, cpu: Double,
                               frames: [Double], from: CGFloat, to: CGFloat) {
        let busySum = busy.reduce(0, +)
        print(String(format: "%@ process CPU %.2f ms  instr %.0f M  main-loop p95 %.2f ms  samples > 24 ms %d/%d  late p95 %.2f  layout p95 %.2f ms  busy p95 %.2f max %.2f sum %.0f ms  busy > 16.7 ms %d/%d  offset %.0f → %.0f  elapsed %.0f ms  at %.2f–%.2f s",
                     name, (cpuSeconds() - cpu) * 1_000, Double(instructions() &- actionInstructions) / 1e6,
                     percentile(frames, 0.95), frames.count { $0 > 24 },
                     frames.count, percentile(lateness, 0.95), percentile(work, 0.95),
                     busy.isEmpty ? 0 : percentile(busy, 0.95), busy.max() ?? 0, busySum, busy.count { $0 > 16.7 }, busy.count,
                     from, to, milliseconds(began.duration(to: clock.now)), actionStart, sinceLaunch()))
        lateness = []
        work = []
        busy = []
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

    /// Instructions the process retired: steadier than CPU time on a busy
    /// machine (core type and clock do not change it).
    private static func instructions() -> UInt64 {
        var info = rusage_info_v4()
        let ok = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, $0) }
        }
        return ok == 0 ? info.ri_instructions : 0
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
