// Fleet Home's quick look: a short look at one agent without leaving the
// board. The same scoped view holds the answer, conversation and terminal.
import SwiftUI

enum FleetQuickLookTab: String, CaseIterable, Identifiable {
    case summary, conversation, terminal

    var id: Self { self }

    var title: LocalizedStringKey {
        switch self {
        case .summary: "Summary"
        case .conversation: "Conversation"
        case .terminal: "Terminal"
        }
    }
}

struct FleetQuickLookTarget: Identifiable, Equatable {
    let agentID: String
    var initialTab: FleetQuickLookTab = .summary
    var id: String { agentID }
}

enum FleetQuickLookText {
    /// Removes terminal control sequences (CSI, OSC, other escapes) and the
    /// blank padding below the content, keeping the last `lines` lines.
    static func plain(_ screen: String, lines: Int = 40) -> String {
        var text = screen
        let patterns = [
            "\u{1B}\\][^\u{07}\u{1B}]*(?:\u{07}|\u{1B}\\\\)", // OSC … BEL / ST
            "\u{1B}\\[[0-?]*[ -/]*[@-~]", // CSI
            "\u{1B}[@-Z\\\\-_]", // other two-byte escapes
        ]
        for pattern in patterns {
            text = text.replacingOccurrences(of: pattern, with: "", options: .regularExpression)
        }
        var rows = text.components(separatedBy: .newlines).map { row in
            String(row.reversed().drop(while: { $0 == " " }).reversed())
        }
        while let last = rows.last, last.isEmpty { rows.removeLast() }
        return rows.suffix(lines).joined(separator: "\n")
    }

    /// The opening of a longer text, for a summary line: Markdown markers
    /// and blank lines removed, cut near `limit` characters at the end of a
    /// sentence or word.
    static func digest(_ text: String?, limit: Int = 320) -> String? {
        guard let text else { return nil }
        let lines = text.components(separatedBy: .newlines)
            .map { line -> String in
                var line = line.trimmingCharacters(in: .whitespaces)
                while let first = line.first, "#>*-`".contains(first) {
                    line = String(line.dropFirst()).trimmingCharacters(in: .whitespaces)
                }
                return line
            }
            .filter { !$0.isEmpty && !$0.allSatisfy { "-=*_`|".contains($0) } }
        let joined = lines.joined(separator: " ")
        guard !joined.isEmpty else { return nil }
        guard joined.count > limit else { return joined }
        let head = String(joined.prefix(limit))
        if let stop = head.lastIndex(where: { ".!?。".contains($0) }), head.distance(from: head.startIndex, to: stop) > limit / 2 {
            return String(head[...stop])
        }
        if let space = head.lastIndex(of: " ") { return String(head[..<space]) + "…" }
        return head + "…"
    }
}

struct FleetQuickLookView: View {
    @ObservedObject var model: AppModel
    let target: FleetQuickLookTarget
    /// The unit the agent belongs to, as the board has it now.
    let work: FleetWork?
    @Binding var draft: FleetReplyDraft
    let submit: () -> Void
    let openFull: (TendHostedAgent) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var tab: FleetQuickLookTab = .summary
    @StateObject private var attachment = FleetPaneAttachment()

    private var hosted: TendHostedAgent? {
        model.hostedAgent(id: target.agentID)
    }

    /// The answer field belongs here only when the unit's reply goes to this
    /// agent, or a draft for it is still open.
    private var showsReply: Bool {
        guard let work else { return false }
        if let reply = FleetBoard.replyTarget(for: work) { return reply.agentID == target.agentID }
        return draft.target?.agentID == target.agentID && !draft.isIdle
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            header
            if let hosted {
                let tabs: [FleetQuickLookTab] = hosted.hasQuickLookTerminal ? FleetQuickLookTab.allCases : [.summary, .conversation]
                TendSegmented(selection: $tab, options: tabs) { Text($0.title) }
                    .accessibilityLabel("Agent detail")
                switch tabs.contains(tab) ? tab : .summary {
                case .summary:
                    ScrollView {
                        VStack(alignment: .leading, spacing: 12) {
                            if ["waiting_input", "waiting_choice"].contains(hosted.agent.state), hosted.pane != nil {
                                FleetChoicePanel(model: model, hosted: hosted) {
                                    if showsReply, let work {
                                        FleetReplyField(work: work, draft: $draft, submit: submit)
                                    }
                                }
                                summary(hosted)
                            } else {
                                summary(hosted)
                                if showsReply, let work {
                                    FleetReplyField(work: work, draft: $draft, submit: submit)
                                }
                            }
                        }
                    }
                case .conversation:
                    ScrollView { FleetAgentConversation(agent: hosted.agent).padding(12) }
                case .terminal:
                    if let pane = hosted.pane {
                        let watchPane = TendWatchPane(host: hosted.host, pane: pane, agent: hosted.agent)
                        WatchLivePanePanel(pane: watchPane, model: model, attachment: attachment)
                            .id(watchPane.id)
                    } else if let id = hosted.localTerminalID,
                              let session = model.sessions.first(where: { $0.id == id && !$0.exited }) {
                        TerminalPane(
                            client: model.client,
                            sessionID: id,
                            replayInitialHistory: session.hasBeenAttached == true,
                            showsToolbar: false,
                            onExit: { Task { await model.refresh() } }
                        )
                        .id(id)
                    } else {
                        ConsoleUnavailableView(
                            title: "Terminal unavailable", systemImage: "terminal",
                            description: "The agent no longer has a live terminal."
                        )
                    }
                }
            } else {
                Text("This agent is no longer running.")
                    .foregroundStyle(.secondary)
                Spacer(minLength: 0)
            }
            HStack {
                Spacer()
                Button("Close") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                if let hosted {
                    Button(hosted.pane == nil ? "Open Agent" : "Open Pane") {
                        dismiss()
                        openFull(hosted)
                    }
                    .buttonStyle(.tendPrimary)
                    .keyboardShortcut(.return, modifiers: .command)
                    .help("Go to the full view (⌘↩)")
                }
            }
        }
        .padding(20)
        .frame(minWidth: 640, idealWidth: 760, minHeight: 500, idealHeight: 600)
        .onAppear { tab = target.initialTab }
    }

    private var header: some View {
        HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 4) {
                Text(work?.title ?? hosted.map(FleetBoard.owner) ?? "")
                    .font(TendType.page)
                    .lineLimit(2)
                if let hosted {
                    HStack(spacing: 6) {
                        AgentStatusTag(status: hosted.agent.status)
                        TendAgentLogo(kind: hosted.agent.kind, size: 13)
                        Text(FleetBoard.owner(hosted))
                            .foregroundStyle(.secondary)
                        if let repo = work?.repo {
                            Text("· \(repo)")
                                .foregroundStyle(.secondary)
                        }
                    }
                    .font(TendType.meta)
                }
            }
            Spacer(minLength: 0)
        }
    }

    private func summary(_ hosted: TendHostedAgent) -> some View {
        let agent = hosted.agent
        let status = agent.status
        let now = status.needsAttention
            ? FleetBoard.question(for: agent, now: .now)
            : FleetBoard.statusLine(for: agent, now: .now)
        let since = TendUsageTimestamp.parse(agent.stateEnteredAt ?? agent.lastActivityAt)
        return VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Text(status.needsAttention ? "Needs you" : "Now")
                        .font(TendType.label.weight(.semibold))
                        .foregroundStyle(status.needsAttention ? Color.orange : Color.secondary)
                    if let since {
                        Text(since, format: .relative(presentation: .numeric, unitsStyle: .abbreviated))
                            .font(TendType.meta)
                            .foregroundStyle(.tertiary)
                            .monospacedDigit()
                    }
                }
                Text(now)
                    .font(TendType.body.weight(status.needsAttention ? .semibold : .regular))
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            if let work, work.stages.count > 1 {
                summaryRow("Stages", work.stages.map { "\($0.name) \(stageMark($0.state))" }.joined(separator: " → "))
            }
            if let asked = FleetQuickLookText.digest(agent.lastPrompt, limit: 200) {
                summaryRow("Asked", asked)
            }
            if let result = FleetQuickLookText.digest(agent.lastResponse), result != now {
                summaryRow("Latest result", result)
            }
            if let recap = FleetQuickLookText.digest(agent.recap), recap != now {
                summaryRow("Session recap", recap)
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(TendTheme.panelFill, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
    }

    private func summaryRow(_ title: LocalizedStringKey, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(title)
                .font(TendType.label.weight(.semibold))
                .foregroundStyle(.secondary)
            Text(text)
                .font(TendType.body)
                .foregroundStyle(.primary.opacity(0.85))
                .lineLimit(4)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
        }
    }

    private func stageMark(_ state: FleetWorkStage.State) -> String {
        switch state {
        case .done: "✓"
        case .running: "●"
        case .needsYou: "!"
        case .waiting: "○"
        }
    }

}

extension TendHostedAgent {
    var localTerminalID: String? {
        guard host.local, let surface = agent.surface, surface.kind == "pty" else { return nil }
        return surface.id
    }

    var hasQuickLookTerminal: Bool { pane != nil || localTerminalID != nil }
}
