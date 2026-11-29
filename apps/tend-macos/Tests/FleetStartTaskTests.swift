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

@Test func startTaskNeedsAPromptConsentAndNoBlocker() {
    func can(_ prompt: String, _ blocker: OnboardingFirstAgent.Blocker? = nil, starting: Bool = false, consent: Bool = true) -> Bool {
        FleetStartTask.canStart(prompt: prompt, blocker: blocker, isStarting: starting, allowsUnattended: consent)
    }
    #expect(can("fix the login timeout"))
    #expect(!can("  \n"))
    #expect(!can("fix it", .missingFolder))
    #expect(!can("fix it", .checking))
    #expect(!can("fix it", starting: true))
    // Agents start with permission prompts off: never without the tick.
    #expect(!can("fix it", consent: false))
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
