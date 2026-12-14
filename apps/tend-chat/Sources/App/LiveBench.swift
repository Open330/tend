// `Tend Chat --bench-live <origin> <token> <seconds> <out>` (macOS): connects
// the real ChatStore to a dashboard as if a window were on screen, and writes
// when each "bench-answer-N" appears in the chat. Preferences go to a
// throwaway defaults suite, nothing to the keychain, no notifications. See
// PERFORMANCE.md (live bench).
#if os(macOS)
import AppKit

@MainActor
enum LiveBench {
    static func runIfAsked() {
        let arguments = CommandLine.arguments
        guard let i = arguments.firstIndex(of: "--bench-live"), i + 4 < arguments.count,
              let origin = URL(string: arguments[i + 1]), let seconds = Double(arguments[i + 3]) else { return }
        let token = arguments[i + 2]
        let out = URL(fileURLWithPath: arguments[i + 4])
        NSApplication.shared.setActivationPolicy(.accessory)
        Task { @MainActor in
            let name = "dev.tend.chat.livebench"
            let suite = UserDefaults(suiteName: name)!
            suite.removePersistentDomain(forName: name)
            let prefs = Preferences(defaults: suite)
            prefs.notifyNeedsYou = false
            prefs.notifyFinished = false
            ChatStore.benchSeen = true
            let store = ChatStore(prefs: prefs, archive: nil)
            store.connect(Pairing(origin: origin, token: token))
            var shown = Set<String>()
            var lines: [String] = []
            let start = Date()
            while Date().timeIntervalSince(start) < seconds {
                for message in store.messages where message.text.hasPrefix("bench-answer-") && !shown.contains(message.text) {
                    shown.insert(message.text)
                    lines.append("\(Int64(Date().timeIntervalSince1970 * 1000)) shown \(message.text.dropFirst("bench-answer-".count))")
                }
                try? await Task.sleep(for: .milliseconds(20))
            }
            store.stop()
            try? (lines.joined(separator: "\n") + "\n").write(to: out, atomically: true, encoding: .utf8)
            suite.removePersistentDomain(forName: name)
            exit(0)
        }
        NSApplication.shared.run()
    }
}
#endif
