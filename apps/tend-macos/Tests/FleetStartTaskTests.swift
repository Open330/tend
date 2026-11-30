import Foundation
import Testing
@testable import Tend

private func fleetHost(_ alias: String, local: Bool) throws -> TendFleetHost {
    try JSONDecoder().decode(TendFleetHost.self, from: Data(
        #"{"alias":"\#(alias)","local":\#(local),"mode":"control","state":"online"}"#.utf8
    ))
}

private func session(_ alias: String, id: String, name: String, panes: Int) throws -> TendWatchSession {
    let identity = TendFleetHostIdentity(alias: alias, local: true, state: "online", mode: "control")
    let paneList = try (0..<panes).map { index in
        let info = try JSONDecoder().decode(TendPaneInfo.self, from: Data("""
        {"pane_id":"%\(index)","session_id":"\(id)","session":"\(name)","window_id":"@1","window_name":"w",
         "window_index":"0","pane_index":"\(index)","current_command":"zsh","title":"","current_path":"/tmp"}
        """.utf8))
        return TendWatchPane(host: identity, pane: info, agent: nil)
    }
    return TendWatchSession(
        hostAlias: alias, socket: "/tmp/tmux.sock", sessionID: id, name: name,
        windows: [TendWatchWindow(
            hostAlias: alias, socket: "/tmp/tmux.sock", sessionID: id, windowID: "@1",
            name: "w", index: "0", panes: paneList
        )]
    )
}

@Test func startTaskNeedsAPromptAndNoBlocker() {
    func can(_ prompt: String, _ blocker: FleetStartBlocker? = nil, starting: Bool = false) -> Bool {
        FleetStartTask.canStart(prompt: prompt, blocker: blocker, isStarting: starting)
    }
    #expect(can("fix the login timeout"))
    #expect(!can("  \n"))
    #expect(!can("fix it", .base(.missingFolder)))
    #expect(!can("fix it", .base(.checking)))
    #expect(!can("fix it", .noTmux(brew: nil)))
    #expect(!can("fix it", .trustPending(.claude)))
    #expect(!can("fix it", starting: true))
}

@Test func startTaskKeepsTextTypedDuringTheLaunch() {
    #expect(FleetStartTask.draftAfterStart(current: "fix it\n", submitted: "fix it") == "")
    #expect(FleetStartTask.draftAfterStart(current: "fix it and more", submitted: "fix it") == "fix it and more")
}

@Test func existingSessionsListOnlyThisMacsSessionsWithPanesByName() throws {
    let local = TendWatchHost(host: try fleetHost("mac", local: true), sessions: [
        try session("mac", id: "$2", name: "web", panes: 2),
        try session("mac", id: "$1", name: "api", panes: 1),
        try session("mac", id: "$3", name: "empty", panes: 0),
    ])
    let remote = TendWatchHost(host: try fleetHost("mini", local: false), sessions: [
        try session("mini", id: "$1", name: "remote", panes: 3),
    ])
    let listed = FleetStartTask.existingSessions(in: [remote, local])
    #expect(listed.map(\.name) == ["api", "web"])
    #expect(listed.last?.paneCount == 2)
    #expect(listed.last?.windowCount == 1)
    #expect(listed.first?.firstWindow?.sessionID == "$1")
}

// MARK: - C3-A: what Start still needs

private typealias Ready = FleetStartReadiness

@Test func startBlockersComeInTheOrderTheyAreFixed() {
    func blocker(
        base: OnboardingFirstAgent.Blocker? = nil,
        tmux: Bool? = true,
        brew: String? = "/opt/homebrew/bin/brew",
        provider: FleetProviderReadiness = .unknown,
        acknowledged: Bool = false
    ) -> FleetStartBlocker? {
        Ready.blocker(base: base, tmuxInstalled: tmux, brew: brew, program: .claude, provider: provider, trustAcknowledged: acknowledged)
    }
    #expect(blocker(base: .notConnected, tmux: false) == .base(.notConnected))
    #expect(blocker(base: .noAgentCLI, tmux: false) == .base(.noAgentCLI))
    // tmux comes before the folder, and is still being read while nil.
    #expect(blocker(base: .missingFolder, tmux: false) == .noTmux(brew: "/opt/homebrew/bin/brew"))
    #expect(blocker(tmux: nil) == .base(.checking))
    #expect(blocker(tmux: false, brew: nil) == .noTmux(brew: nil))
    #expect(blocker(base: .missingFolder) == .base(.missingFolder))
    #expect(blocker(provider: .init(signedIn: false, trusted: false)) == .notSignedIn(.claude))
    #expect(blocker(provider: .init(signedIn: true, trusted: false)) == .trustPending(.claude))
    // Answering trust in the agent's tab is the person's choice.
    #expect(blocker(provider: .init(signedIn: true, trusted: false), acknowledged: true) == nil)
    // Anything Tend could not tell never blocks.
    #expect(blocker(provider: .unknown) == nil)
    #expect(blocker(provider: .init(signedIn: nil, trusted: true)) == nil)
}

private func files(_ entries: [String: String]) -> ((String) -> Data?, (String) -> Bool) {
    ({ entries[$0].map { Data($0.utf8) } }, { entries[$0] != nil })
}

@Test func claudeSignInAndTrustAreReadFromItsStateFile() {
    let home = "/Users/me"
    // Never run here: its first run asks to sign in.
    var (read, exists) = files([:])
    #expect(Ready.claude(folder: "/Users/me/app", home: home, environment: [:], read: read, exists: exists)
        == .init(signedIn: false, trusted: nil))
    // A custom config dir that is missing could be anywhere: unknown.
    #expect(Ready.claude(folder: nil, home: home, environment: ["CLAUDE_CONFIG_DIR": "/x"], read: read, exists: exists)
        == .unknown)
    // An exported key, token or Bedrock/Vertex setup may need no sign-in.
    #expect(Ready.claude(folder: nil, home: home, environment: [Ready.claudeKeySet: "1"], read: read, exists: exists)
        == .unknown)
    (read, exists) = files(["/Users/me/.claude.json": #"{"oauthAccount":{"emailAddress":"a"},"projects":{"/Users/me":{"hasTrustDialogAccepted":true}}}"#])
    #expect(Ready.claude(folder: "/Users/me/src/app", home: home, environment: [:], read: read, exists: exists)
        == .init(signedIn: true, trusted: true))
    (read, exists) = files(["/Users/me/.claude.json": #"{"projects":{"/Users/me/other":{"hasTrustDialogAccepted":true}}}"#])
    // Ran but no oauthAccount: maybe an API key; unknown, never "not signed in".
    #expect(Ready.claude(folder: "/Users/me/app", home: home, environment: [:], read: read, exists: exists)
        == .init(signedIn: nil, trusted: false))
    (read, exists) = files(["/cfg/.claude.json": #"{"oauthAccount":{}}"#])
    #expect(Ready.claude(folder: nil, home: home, environment: ["CLAUDE_CONFIG_DIR": "/cfg"], read: read, exists: exists).signedIn == true)
    (read, exists) = files(["/Users/me/.claude.json": "not json"])
    #expect(Ready.claude(folder: "/a", home: home, environment: [:], read: read, exists: exists) == .unknown)
}

@Test func codexSignInAndTrustAreReadFromItsHome() {
    let home = "/Users/me"
    var (read, exists) = files([:])
    // No auth.json alone tells nothing (keychain credentials): only
    // `codex login status` decides.
    #expect(Ready.codex(folder: "/r", gitRoot: nil, home: home, environment: [:], read: read, exists: exists)
        == .init(signedIn: nil, trusted: false))
    #expect(Ready.codex(folder: nil, gitRoot: nil, home: home, environment: [:], loginStatus: false, read: read, exists: exists)
        .signedIn == false)
    // A keychain store: no file, and Codex says it is signed in.
    (read, exists) = files(["/Users/me/.codex/config.toml": "cli_auth_credentials_store = \"keyring\"\n"])
    #expect(Ready.codex(folder: nil, gitRoot: nil, home: home, environment: [:], loginStatus: true, read: read, exists: exists)
        .signedIn == true)
    #expect(Ready.codexLoginStatus(exitCode: 0, output: "Logged in using ChatGPT") == true)
    #expect(Ready.codexLoginStatus(exitCode: 1, output: "Not logged in") == false)
    #expect(Ready.codexLoginStatus(exitCode: 2, output: "error: unrecognized subcommand") == nil)
    (read, exists) = files([:])
    // An exported OpenAI key may be all it needs.
    #expect(Ready.codex(folder: nil, gitRoot: nil, home: home, environment: [Ready.openAIKeySet: "1"], read: read, exists: exists).signedIn == nil)
    (read, exists) = files([
        "/c/auth.json": "{}",
        "/c/config.toml": "model = \"o3\"\n[projects.\"/src/repo\"]\ntrust_level = \"trusted\"\n",
    ])
    let env = ["CODEX_HOME": "/c"]
    // The Git root's trust covers a folder inside it.
    #expect(Ready.codex(folder: "/src/repo/sub", gitRoot: "/src/repo", home: home, environment: env, read: read, exists: exists)
        == .init(signedIn: true, trusted: true))
    #expect(Ready.codex(folder: "/elsewhere", gitRoot: nil, home: home, environment: env, read: read, exists: exists)
        == .init(signedIn: true, trusted: false))
    // Another model provider needs no sign-in: unknown.
    (read, exists) = files(["/Users/me/.codex/config.toml": "model_provider = \"ollama\"\n"])
    #expect(Ready.codex(folder: nil, gitRoot: nil, home: home, environment: [:], read: read, exists: exists).signedIn == nil)
    // The path in a form this does not read: unknown, not pending.
    #expect(Ready.codexTrust(lines: [#"projects = { "/src/repo" = { trust_level = "trusted" } }"#], path: "/src/repo") == nil)
    #expect(Ready.codexTrust(lines: ["[projects.'/src/repo']", "trust_level = \"untrusted\""], path: "/src/repo") == true)
}

@Test func anAccountShimOrAnUnreadShellTellsNothing() {
    let (read, exists) = files([:])
    func readiness(launcher: String?, environment: [String: String]?) -> FleetProviderReadiness {
        Ready.readiness(program: .claude, launcher: launcher, folder: "/a", gitRoot: nil, home: "/Users/me",
                        environment: environment, read: read, exists: exists)
    }
    #expect(readiness(launcher: "/Users/me/Library/Application Support/aas/shims/claude", environment: [:]) == .unknown)
    #expect(readiness(launcher: "/usr/local/bin/claude", environment: nil) == .unknown)
    #expect(readiness(launcher: "/usr/local/bin/claude", environment: [:]).signedIn == false)
    #expect(Ready.readiness(program: .opencode, launcher: nil, folder: "/a", gitRoot: nil, home: "/h",
                            environment: [:], read: read, exists: exists) == .unknown)
}

@Test func theShellProbeReadsOnlyItsMarkerLine() {
    let output = "Last login: today\nwelcome\n\n\(Ready.shellMarker)/cfg\u{1F}\u{1F}1\u{1F}11\n"
    #expect(Ready.shellEnvironment(from: output)
        == ["CLAUDE_CONFIG_DIR": "/cfg", Ready.openAIKeySet: "1", Ready.claudeKeySet: "1"])
    #expect(Ready.shellEnvironment(from: "\(Ready.shellMarker)\u{1F}\u{1F}\u{1F}\n") == [:])
    #expect(Ready.shellEnvironment(from: "\(Ready.shellMarker)\u{1F}\u{1F}\n") == nil)
    #expect(Ready.shellEnvironment(from: "zsh: command not found") == nil)
}

@Test func fixCommandsQuoteTheFolder() {
    #expect(Ready.trustCommand(.claude, folder: "/Users/me/it's here") == "cd '/Users/me/it'\\''s here' && claude")
    #expect(Ready.signInCommand(.codex) == "codex login")
    #expect(Ready.trustCommand(.opencode, folder: "/a") == nil)
    #expect(Ready.brewPath { $0 == "/usr/local/bin/brew" } == "/usr/local/bin/brew")
    #expect(Ready.brewPath { _ in false } == nil)
    #expect(Ready.ancestors(of: "/a/b") == ["/a/b", "/a", "/"])
}
