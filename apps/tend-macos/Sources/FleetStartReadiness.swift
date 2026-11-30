import Foundation

// MARK: - What Start still needs (C3-A)

/// Why Home's Start box cannot start yet, first problem first. Each one the
/// box shows with its fix; the draft stays in the box meanwhile. Anything
/// Tend could not tell is never a blocker.
enum FleetStartBlocker: Equatable, Sendable {
    /// tendd, the agent CLIs or the folder (shared with the Welcome Guide).
    case base(OnboardingFirstAgent.Blocker)
    /// No tmux on this Mac. `brew` is Homebrew's path when the one-press
    /// install can run; nil means the box gives the exact instruction.
    case noTmux(brew: String?)
    /// The agent CLI has never been signed in on this Mac.
    case notSignedIn(TendAgentProgram)
    /// The agent will ask whether it may work in this folder.
    case trustPending(TendAgentProgram)
}

/// What the box read about the selected agent; nil fields could not be told.
struct FleetProviderReadiness: Equatable, Sendable {
    var signedIn: Bool?
    var trusted: Bool?

    static let unknown = FleetProviderReadiness(signedIn: nil, trusted: nil)
}

enum FleetStartReadiness {
    /// The base blocker first (connection, probes, CLIs), then tmux, the
    /// folder, sign-in and trust. `tmuxInstalled == nil` is still checking.
    static func blocker(
        base: OnboardingFirstAgent.Blocker?,
        tmuxInstalled: Bool?,
        brew: String?,
        program: TendAgentProgram?,
        provider: FleetProviderReadiness,
        trustAcknowledged: Bool
    ) -> FleetStartBlocker? {
        // Not connected, checking and "no agent CLI" come before tmux; a
        // missing folder comes after it, so tmux is the first thing fixed.
        switch base {
        case .notConnected?, .checking?, .daemonTooOld?, .noAgentCLI?:
            return base.map(FleetStartBlocker.base)
        case .missingFolder?, nil:
            break
        }
        guard let tmuxInstalled else { return .base(.checking) }
        guard tmuxInstalled else { return .noTmux(brew: brew) }
        if let base { return .base(base) }
        guard let program else { return nil }
        if provider.signedIn == false { return .notSignedIn(program) }
        if provider.trusted == false, !trustAcknowledged { return .trustPending(program) }
        return nil
    }

    /// Homebrew, where its installer puts it.
    static func brewPath(isExecutable: (String) -> Bool) -> String? {
        ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"].first(where: isExecutable)
    }

    /// An `aas` (account switcher) shim picks the provider's profile at
    /// exec time, so the files below say nothing about it.
    static func isAccountShim(_ path: String?) -> Bool {
        path?.contains("/aas/shims/") == true
    }

    /// The command the box offers to sign an agent in.
    static func signInCommand(_ program: TendAgentProgram) -> String? {
        switch program {
        case .codex: "codex login"
        case .claude: "claude"
        case .agy, .opencode: nil
        }
    }

    /// The command that runs the agent once in `folder`, where it asks
    /// whether to trust it.
    static func trustCommand(_ program: TendAgentProgram, folder: String) -> String? {
        let quoted = "'" + folder.replacingOccurrences(of: "'", with: "'\\''") + "'"
        switch program {
        case .claude: return "cd \(quoted) && claude"
        case .codex: return "cd \(quoted) && codex"
        case .agy, .opencode: return nil
        }
    }

    /// Sign-in and folder trust, read from the provider's own files only.
    /// `environment` is the agent's (the app's plus the login shell's); nil
    /// when the shell could not be read, which makes everything unknown.
    static func readiness(
        program: TendAgentProgram,
        launcher: String?,
        folder: String?,
        gitRoot: String?,
        home: String,
        environment: [String: String]?,
        codexLoginStatus: Bool? = nil,
        read: (String) -> Data?,
        exists: (String) -> Bool
    ) -> FleetProviderReadiness {
        guard let environment, !isAccountShim(launcher) else { return .unknown }
        switch program {
        case .claude:
            return claude(folder: folder, home: home, environment: environment, read: read, exists: exists)
        case .codex:
            return codex(
                folder: folder, gitRoot: gitRoot, home: home, environment: environment,
                loginStatus: codexLoginStatus, read: read, exists: exists
            )
        case .agy, .opencode:
            return .unknown
        }
    }

    private static func nonEmpty(_ value: String?) -> String? {
        value.flatMap { $0.isEmpty ? nil : $0 }
    }

    /// Claude Code keeps its state in `~/.claude.json` (or
    /// `$CLAUDE_CONFIG_DIR/.claude.json`). No file: Claude has never run
    /// here, and its first run asks to sign in. A sign-in shows as
    /// `oauthAccount`; an API key or other setup cannot be told from the
    /// file. Folder trust is `projects[path].hasTrustDialogAccepted` on the
    /// folder or any folder above it.
    static func claude(
        folder: String?,
        home: String,
        environment: [String: String],
        read: (String) -> Data?,
        exists: (String) -> Bool
    ) -> FleetProviderReadiness {
        let configDir = nonEmpty(environment["CLAUDE_CONFIG_DIR"])
        let file = ((configDir ?? home) as NSString).appendingPathComponent(".claude.json")
        guard let data = read(file) else {
            // A custom config dir that is missing, or an unreadable file
            // that exists, cannot be told apart from a setup elsewhere.
            // An exported key (or Bedrock/Vertex) may be the whole setup.
            guard configDir == nil, !exists(file), environment[claudeKeySet] == nil else { return .unknown }
            return FleetProviderReadiness(signedIn: false, trusted: nil)
        }
        guard let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
            return .unknown
        }
        let signedIn: Bool? = json["oauthAccount"] is [String: Any] ? true : nil
        guard let folder else { return FleetProviderReadiness(signedIn: signedIn, trusted: nil) }
        let projects = json["projects"] as? [String: Any] ?? [:]
        let trusted = ancestors(of: folder).contains { path in
            (projects[path] as? [String: Any])?["hasTrustDialogAccepted"] as? Bool == true
        }
        return FleetProviderReadiness(signedIn: signedIn, trusted: trusted)
    }

    /// Codex signed in: `$CODEX_HOME/auth.json` (default `~/.codex`) proves
    /// it. Without the file only Codex's own `codex login status` decides
    /// (`loginStatus`): credentials may live in the keychain, and a
    /// non-OpenAI `model_provider` or an exported key needs none, so a
    /// missing file alone never blocks. Trust is a `[projects."<path>"]`
    /// table with a `trust_level` (trusted or not, Codex asks no more) for
    /// the folder or its Git root.
    static func codex(
        folder: String?,
        gitRoot: String?,
        home: String,
        environment: [String: String],
        loginStatus: Bool? = nil,
        read: (String) -> Data?,
        exists: (String) -> Bool
    ) -> FleetProviderReadiness {
        let codexHome = nonEmpty(environment["CODEX_HOME"]) ?? (home as NSString).appendingPathComponent(".codex")
        let configPath = (codexHome as NSString).appendingPathComponent("config.toml")
        let config = read(configPath).map { String(decoding: $0, as: UTF8.self) }
        if config == nil, exists(configPath) { return .unknown }
        let lines = (config ?? "").split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }
        let otherProvider = lines.contains { line in
            guard line.hasPrefix("model_provider") else { return false }
            return !line.contains("\"openai\"") && !line.contains("'openai'")
        }
        let signedIn: Bool? = exists((codexHome as NSString).appendingPathComponent("auth.json"))
            ? true : (otherProvider || environment[openAIKeySet] != nil ? nil : loginStatus)
        let candidates = [folder, gitRoot].compactMap { $0 }
        guard !candidates.isEmpty else { return FleetProviderReadiness(signedIn: signedIn, trusted: nil) }
        var trusted: Bool? = false
        for path in candidates {
            switch codexTrust(lines: lines, path: path) {
            case true?: return FleetProviderReadiness(signedIn: signedIn, trusted: true)
            case nil: trusted = nil
            case false?: break
            }
        }
        return FleetProviderReadiness(signedIn: signedIn, trusted: trusted)
    }

    /// true: a `[projects."<path>"]` table sets `trust_level`. false: the
    /// path is nowhere in the file. nil: it is there in a form this does
    /// not read.
    static func codexTrust(lines: [String], path: String) -> Bool? {
        let headers = ["[projects.\"\(path)\"]", "[projects.'\(path)']"]
        var inTable = false
        var mentioned = false
        for line in lines {
            if line.hasPrefix("[") {
                inTable = headers.contains(line)
                mentioned = mentioned || inTable
                continue
            }
            if inTable, line.hasPrefix("trust_level") { return true }
            if line.contains("\"\(path)\"") || line.contains("'\(path)'") { mentioned = true }
        }
        return mentioned ? nil : false
    }

    /// `/a/b/c`, `/a/b`, `/a`, `/`.
    static func ancestors(of path: String) -> [String] {
        var result: [String] = []
        var current = (path as NSString).standardizingPath
        while true {
            result.append(current)
            let parent = (current as NSString).deletingLastPathComponent
            if parent == current || parent.isEmpty { break }
            current = parent
        }
        return result
    }

    /// The marker the login-shell probe prints around the variables.
    static let shellMarker = "__TEND_START_ENV__"
    /// Set in the agent environment when the shell exports an OpenAI key.
    static let openAIKeySet = "TEND_OPENAI_API_KEY_SET"
    /// Set when the shell exports an Anthropic key, token, or Bedrock/Vertex.
    static let claudeKeySet = "TEND_CLAUDE_KEY_SET"

    /// Reads `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and whether an
    /// `OPENAI_API_KEY` is set (never its value) from the probe's output;
    /// nil when the marker line is missing.
    static func shellEnvironment(from output: String) -> [String: String]? {
        guard let line = output.split(whereSeparator: \.isNewline).last(where: { $0.hasPrefix(shellMarker) }) else {
            return nil
        }
        let fields = line.dropFirst(shellMarker.count).split(separator: "\u{1F}", omittingEmptySubsequences: false)
        guard fields.count == 4 else { return nil }
        var environment: [String: String] = [:]
        if !fields[0].isEmpty { environment["CLAUDE_CONFIG_DIR"] = String(fields[0]) }
        if !fields[1].isEmpty { environment["CODEX_HOME"] = String(fields[1]) }
        if fields[2] == "1" { environment[openAIKeySet] = "1" }
        if !fields[3].isEmpty { environment[claudeKeySet] = "1" }
        return environment
    }

    /// The agent's environment as a pane's interactive shell sets it: the
    /// app's, overridden by what the login shell exports. nil when the shell
    /// did not answer in time.
    static func agentEnvironment() async -> [String: String]? {
        let shell = ProcessInfo.processInfo.environment["SHELL"].flatMap { $0.isEmpty ? nil : $0 } ?? "/bin/zsh"
        let script = "printf '\\n\(shellMarker)%s\\037%s\\037%s\\037%s\\n' \"$CLAUDE_CONFIG_DIR\" \"$CODEX_HOME\" "
            + "\"${OPENAI_API_KEY:+1}\" \"${ANTHROPIC_API_KEY:+1}${ANTHROPIC_AUTH_TOKEN:+1}${CLAUDE_CODE_USE_BEDROCK:+1}${CLAUDE_CODE_USE_VERTEX:+1}\""
        guard let output = await InstalledTools.runCapturing(shell, ["-ilc", script], timeout: 5),
              let fromShell = shellEnvironment(from: output)
        else { return nil }
        var environment = ProcessInfo.processInfo.environment
        environment.removeValue(forKey: "CLAUDE_CONFIG_DIR")
        environment.removeValue(forKey: "CODEX_HOME")
        let own = ProcessInfo.processInfo.environment
        environment[openAIKeySet] = own["OPENAI_API_KEY"]?.isEmpty == false ? "1" : nil
        let claudeKeys = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"]
        environment[claudeKeySet] = claudeKeys.contains { own[$0]?.isEmpty == false } ? "1" : nil
        environment.merge(fromShell) { _, shell in shell }
        return environment
    }

    /// `codex login status`, Codex's own answer: true when it exits 0,
    /// false when it says it is not logged in, nil otherwise (timeout, an
    /// older Codex without the command).
    static func codexLoginStatus(launcher: String, environment: [String: String]) async -> Bool? {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                let process = Process()
                process.executableURL = URL(fileURLWithPath: launcher)
                process.arguments = ["login", "status"]
                process.environment = environment
                let pipe = Pipe()
                process.standardOutput = pipe
                process.standardError = pipe
                process.standardInput = FileHandle.nullDevice
                do { try process.run() } catch {
                    continuation.resume(returning: nil)
                    return
                }
                let deadline = DispatchWorkItem { if process.isRunning { process.terminate() } }
                DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 5, execute: deadline)
                let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
                process.waitUntilExit()
                deadline.cancel()
                continuation.resume(returning: codexLoginStatus(exitCode: process.terminationStatus, output: output))
            }
        }
    }

    /// Pure part of [`codexLoginStatus`].
    static func codexLoginStatus(exitCode: Int32, output: String) -> Bool? {
        if exitCode == 0 { return output.localizedCaseInsensitiveContains("not logged in") ? false : true }
        return output.localizedCaseInsensitiveContains("not logged in") ? false : nil
    }

    /// The one-press tmux install: `brew install tmux`, without Homebrew's
    /// auto-update. Returns nil on success, else the end of its output.
    static func installTmux(brew: String) async -> String? {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                let process = Process()
                process.executableURL = URL(fileURLWithPath: brew)
                process.arguments = ["install", "tmux"]
                var environment = ProcessInfo.processInfo.environment
                environment["HOMEBREW_NO_AUTO_UPDATE"] = "1"
                environment["HOMEBREW_NO_ENV_HINTS"] = "1"
                environment["NONINTERACTIVE"] = "1"
                let brewBin = (brew as NSString).deletingLastPathComponent
                environment["PATH"] = [brewBin, environment["PATH"] ?? "/usr/bin:/bin"].joined(separator: ":")
                process.environment = environment
                let pipe = Pipe()
                process.standardOutput = pipe
                process.standardError = pipe
                process.standardInput = FileHandle.nullDevice
                do {
                    try process.run()
                } catch {
                    continuation.resume(returning: error.localizedDescription)
                    return
                }
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                process.waitUntilExit()
                guard process.terminationStatus != 0 else {
                    continuation.resume(returning: nil)
                    return
                }
                let tail = String(decoding: data, as: UTF8.self)
                    .split(whereSeparator: \.isNewline).suffix(6).joined(separator: "\n")
                continuation.resume(returning: tail.isEmpty ? "brew exited with status \(process.terminationStatus)" : tail)
            }
        }
    }
}
