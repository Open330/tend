// `Tend Chat --bench-live <origin> <token> <seconds> <out>` (macOS): connects
// the real ChatStore to a dashboard as if a window were on screen, and writes
// when each "bench-answer-N" appears in the chat. Preferences go to a
// throwaway defaults suite, nothing to the keychain, no notifications. See
// PERFORMANCE.md (live bench).
//
// The out file gets one line per event, written as it happens (a killed app
// still leaves what it saw):
//   <ms> start                 connected, before the first fetch
//   <ms> loaded                the first fleet snapshot is applied
//   <ms> shown <n>             bench-answer-<n> is in the chat
//   <ms> shown q<n>            bench-question-<n> is
//   <ms> shown s<k>            the k-th line that is exactly "bench-same" is
//   <ms> dup <key>             a line it already counted is in the chat twice
//   <ms> link = <state>        the live signal changed (live, off, down N, unsupported)
//   <ms> problem = <text>      the line over the composer (`= none` when it clears)
//   <ms> stop <why>            done, signal or not-loaded; the last line
// Only `shown` and `dup` have three fields, so a report that reads `<ms> shown <n>` by
// field count (the first version) still reads this file.
// Exit status: 0 when the chat loaded, 2 when it never did, 3 when the out
// file cannot be written, 128+signal on SIGINT/SIGTERM.
#if os(macOS)
import AppKit

@MainActor
enum LiveBench {
    /// Set by a SIGINT/SIGTERM handler (on the main queue).
    private static var stopSignal: Int32?
    /// Kept alive for the run.
    private static var signalSources: [any DispatchSourceSignal] = []

    static func runIfAsked() {
        let arguments = CommandLine.arguments
        guard let i = arguments.firstIndex(of: "--bench-live"), i + 4 < arguments.count,
              let origin = URL(string: arguments[i + 1]), let seconds = Double(arguments[i + 3]) else { return }
        let token = arguments[i + 2]
        let out = URL(fileURLWithPath: arguments[i + 4])
        guard FileManager.default.createFile(atPath: out.path, contents: nil),
              let file = try? FileHandle(forWritingTo: out) else {
            FileHandle.standardError.write(Data("--bench-live: cannot write \(out.path)\n".utf8))
            exit(3)
        }
        NSApplication.shared.setActivationPolicy(.accessory)
        // Stop early on a signal, but still close the run: `stop signal`.
        signalSources = [SIGINT, SIGTERM].map { number in
            signal(number, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
            source.setEventHandler { MainActor.assumeIsolated { LiveBench.stopSignal = number } }
            source.resume()
            return source
        }
        Task { @MainActor in
            func write(_ event: String) {
                file.write(Data("\(Int64(Date().timeIntervalSince1970 * 1000)) \(event)\n".utf8))
            }
            let name = "dev.tend.chat.livebench"
            let suite = UserDefaults(suiteName: name)!
            suite.removePersistentDomain(forName: name)
            let prefs = Preferences(defaults: suite)
            prefs.notifyNeedsYou = false
            prefs.notifyFinished = false
            ChatStore.benchSeen = true
            let store = ChatStore(prefs: prefs, archive: nil)
            store.connect(Pairing(origin: origin, token: token))
            write("start")
            // How many lines carry each key so far.
            var counted: [String: Int] = [:]
            var loaded = false
            var link = LiveBench.describe(store.link)
            var problem: String?
            let start = Date()
            while Date().timeIntervalSince(start) < seconds, LiveBench.stopSignal == nil {
                if !loaded, store.loaded {
                    loaded = true
                    write("loaded")
                }
                if LiveBench.describe(store.link) != link {
                    link = LiveBench.describe(store.link)
                    write("link = \(link)")
                }
                if store.problem != problem {
                    problem = store.problem
                    write("problem = \(problem.map(LiveBench.oneLine) ?? "none")")
                }
                var seen: [String: Int] = [:]
                for message in store.messages {
                    guard let key = LiveBench.key(message.text) else { continue }
                    seen[key, default: 0] += 1
                }
                for (key, count) in seen.sorted(by: { $0.key < $1.key }) {
                    let before = counted[key, default: 0]
                    if key == "s" {
                        // The same words each turn: every one is its own line.
                        for turn in stride(from: before + 1, through: count, by: 1) { write("shown s\(turn)") }
                    } else {
                        if before == 0 { write("shown \(key)") }
                        if count > max(before, 1) { write("dup \(key)") }
                    }
                    counted[key] = max(before, count)
                }
                try? await Task.sleep(for: .milliseconds(20))
            }
            store.stop()
            write("stop \(LiveBench.stopSignal != nil ? "signal" : loaded ? "done" : "not-loaded")")
            try? file.close()
            suite.removePersistentDomain(forName: name)
            if let caught = LiveBench.stopSignal { exit(128 + caught) }
            if !loaded {
                FileHandle.standardError.write(Data("--bench-live: the chat never loaded (problem: \(problem ?? "none"))\n".utf8))
                exit(2)
            }
            exit(0)
        }
        NSApplication.shared.run()
    }

    private static func describe(_ link: FleetLink) -> String {
        switch link {
        case .off: "off"
        case .live: "live"
        case .down(let failures): "down \(failures)"
        case .unsupported: "unsupported"
        }
    }

    /// "bench-answer-7" → "7", "bench-question-3: …" → "q3", "bench-same" → "s".
    static func key(_ text: String) -> String? {
        if text == "bench-same" { return "s" }
        for (prefix, tag) in [("bench-answer-", ""), ("bench-question-", "q")] {
            guard let range = text.range(of: prefix) else { continue }
            let digits = text[range.upperBound...].prefix(while: \.isNumber)
            if !digits.isEmpty { return tag + digits }
        }
        return nil
    }

    private static func oneLine(_ text: String) -> String {
        text.split(whereSeparator: \.isNewline).joined(separator: " ")
    }
}
#endif
