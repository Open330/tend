import Foundation
import SwiftUI
import Testing
@testable import Tend

private func agent(_ fields: [String: Any]) throws -> TendAgent {
    var wire: [String: Any] = ["kind": "claude_code", "agent_session_id": "s-sdk", "state": "error"]
    wire.merge(fields) { _, new in new }
    return try JSONDecoder().decode(TendAgent.self, from: JSONSerialization.data(withJSONObject: wire))
}

/// The agent detail says each fact once: with the request card shown, the
/// Summary tab does not repeat the card's message or its latest prompt.
@Test @MainActor func agentDetailSummaryDoesNotRepeatTheRequestCard() throws {
    let failed = try agent(["last_response": "500 from the codegen service", "last_prompt": "regenerate the client"])
    #expect(InboxAgentRequestCard.waitingText(failed) == "500 from the codegen service")
    #expect(FleetAgentDetailView.summaryBelowCard(failed, cardShown: true) == nil)
    #expect(FleetAgentDetailView.summaryBelowCard(failed, cardShown: false) == "500 from the codegen service")

    // The card shows the notification; the reply it stopped at is new here.
    let asking = try agent(["state": "waiting_input", "last_notification": "Pick a schema",
                            "last_response": "Two schemas fit; see the diff."])
    #expect(FleetAgentDetailView.summaryBelowCard(asking, cardShown: true) == "Two schemas fit; see the diff.")

    // Only a prompt is retained: the card's Latest prompt already says it.
    let promptOnly = try agent(["last_prompt": "regenerate the client"])
    #expect(FleetAgentDetailView.summaryBelowCard(promptOnly, cardShown: true) == nil)
    #expect(FleetAgentDetailView.summaryBelowCard(promptOnly, cardShown: false) == "regenerate the client")

    // A long notification is the card's to show, whole: nothing caps it, so
    // dropping it from the Summary tab loses nothing.
    let long = (1...30).map { "line \($0)" }.joined(separator: "\n")
    let longAsk = try agent(["state": "waiting_input", "last_notification": long])
    #expect(InboxAgentRequestCard.waitingText(longAsk) == long)
    #expect(FleetAgentDetailView.summaryBelowCard(longAsk, cardShown: true) == nil)
}

/// An answered question stays in the row's last notification; only a state
/// that waits or failed shows it.
@Test @MainActor func anAnsweredQuestionIsNoLongerWhatTheAgentSays() throws {
    let host = TendFleetHostIdentity(alias: "local", local: true, state: "online", mode: "local")
    for state in ["working", "idle", "stopped"] {
        let answered = try agent(["state": state, "last_notification": "Claude asks: Which database?",
                                  "last_response": "Using Postgres."])
        #expect(answered.currentNotice == nil)
        #expect(agentActivity(TendHostedAgent(host: host, agent: answered, pane: nil)) == "Using Postgres.")
    }
    let asking = try agent(["state": "waiting_choice", "last_notification": "Claude asks: Which database?"])
    #expect(asking.currentNotice == "Claude asks: Which database?")
}

/// A question of a Claude that Tend started is answered on its screen's
/// choices; its approvals keep the permission panel.
@Test @MainActor func aQuestionOfATendTaskIsNotAPermission() throws {
    func waits(_ note: String) throws -> Bool {
        let host = try JSONDecoder().decode(TendFleetHost.self, from: JSONSerialization.data(withJSONObject: [
            "alias": "local", "local": true, "mode": "control", "state": "online",
            "remote": [
                "agents": [["kind": "claude_code", "agent_session_id": "s", "pane": "%1",
                            "state": "waiting_choice", "last_notification": note]],
                "panes": [["pane_id": "%1", "title": "t", "session_id": "$1", "session": "shop", "window_id": "@1",
                           "window_name": "w", "window_index": "0", "pane_index": "0", "current_command": "claude",
                           "current_path": "/tmp", "socket": "default", "workspace_id": "shop", "work_id": "TASK-1"]],
            ],
        ]))
        let hosted = try #require(TendExecutionSnapshot(hosts: [host]).hostedAgents.first)
        #expect(hosted.pane?.workID == "TASK-1")
        return FleetChoicePanel<EmptyView>.providerWait(hosted)
    }
    #expect(try !waits("Claude asks: Which database?"))
    #expect(try !waits("waiting on AskUserQuestion"))
    #expect(try waits("Open the agent to answer"))
}
