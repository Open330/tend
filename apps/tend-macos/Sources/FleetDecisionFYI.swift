// Your turn's **FYI** group (C1-A, apps/shared/Design/COUNTS.md): human
// requests their asker declared FYI (`collaboration_fyi_v1`). They owe no
// answer, so they are outside Your turn's number and every badge. Each row
// opens to read like a question, with no answer box: only Seen, which
// tendd records and which clears the FYI on every client. Opening a row
// never marks it seen.
import SwiftUI

extension FleetDecisionFeed {
    /// Seen: the person saw this FYI. This Mac's goes to its tendd
    /// (`decision_seen`), another Fleet host's through it over Fleet
    /// (`decision_seen_on_host`); a refusal shows tendd's words on the row.
    func seen(_ decision: FleetDecision, model: AppModel) async -> Bool {
        guard case .humanRequest(let requestID) = decision.source, decision.isFYI else { return false }
        return await record(decision, model: model) {
            if decision.host.local {
                _ = try await model.client.decisionSeen(requestID: requestID)
            } else {
                _ = try await model.client.decisionSeenOnHost(host: decision.host.alias, requestID: requestID)
            }
            self.settle(decision, model: model)
            await model.refreshOperatorInbox(force: false, hostAliases: [decision.host.alias])
        }
    }
}

enum FleetFYI {
    /// The FYIs among Home's decisions, in their order.
    static func items(_ decisions: [FleetDecision]) -> [FleetDecision] {
        decisions.filter(\.isFYI)
    }
}

struct FleetFYIGroup: View {
    /// The listed FYIs, in the queue's order.
    let decisions: [FleetDecision]
    var busy: Set<String> = []
    var failures: [String: String] = [:]
    var seen: (FleetDecision) -> Void = { _ in }
    var later: (FleetDecision) -> FleetLaterMenu? = { _ in nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider().padding(.bottom, 2)
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: "info.circle")
                    .font(TendType.meta)
                Text("FYI")
                    .font(TendType.label.weight(.semibold))
                Text(verbatim: "\(decisions.count)")
                    .font(TendType.meta)
                    .monospacedDigit()
                    .foregroundStyle(.tertiary)
                Text("Not your turn")
                    .font(TendType.meta)
                    .foregroundStyle(.tertiary)
                Spacer(minLength: 0)
            }
            .foregroundStyle(.secondary)
            .padding(.horizontal, 4)
            .accessibilityElement(children: .combine)
            ForEach(decisions) { decision in
                FleetFYIRow(
                    decision: decision,
                    busy: busy.contains(decision.id),
                    failure: failures[decision.id],
                    seen: { seen(decision) }
                )
                later(decision)
            }
        }
    }
}

/// One FYI: what it says (opened to read in full), who sent it and when,
/// and Seen. No answer box.
struct FleetFYIRow: View {
    let decision: FleetDecision
    var busy = false
    var failure: String?
    var seen: () -> Void = {}
    /// Opens unfolded, for previews and tests.
    var initiallyExpanded = false
    @State private var expanded: Bool?
    @Environment(\.colorScheme) private var colorScheme

    private var isExpanded: Bool { expanded ?? initiallyExpanded }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            // Opening reads it; only Seen marks it seen.
            Button {
                withAnimation(.easeOut(duration: 0.15)) { expanded = !isExpanded }
            } label: {
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Image(systemName: "chevron.right")
                        .font(TendType.glyph)
                        .rotationEffect(.degrees(isExpanded ? 90 : 0))
                        .foregroundStyle(.secondary)
                    Text(verbatim: decision.title)
                        .font(TendType.detail.weight(.semibold))
                        .lineLimit(isExpanded ? nil : 2)
                        .multilineTextAlignment(.leading)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(isExpanded ? String(localized: "Expanded") : String(localized: "Collapsed"))
            if isExpanded, let detail = decision.detail {
                Text(verbatim: detail)
                    .font(TendType.detail)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .textSelection(.enabled)
            }
            HStack(spacing: 6) {
                if let asker = decision.asker {
                    Text(verbatim: asker)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                Text(verbatim: decision.host.alias)
                    .lineLimit(1)
                if let since = decision.since {
                    Text(since, format: .relative(presentation: .numeric, unitsStyle: .abbreviated))
                        .monospacedDigit()
                        .fixedSize()
                }
                Spacer(minLength: 4)
                if busy {
                    ProgressView().controlSize(.mini)
                } else {
                    Button("Seen", action: seen)
                        .buttonStyle(.tendGhost)
                        .controlSize(.small)
                        .help(String(localized: "Mark it seen; it leaves every Tend app. The sender is not woken."))
                }
            }
            .font(TendType.meta)
            .foregroundStyle(.tertiary)
            if let failure {
                Label(failure, systemImage: "exclamationmark.circle")
                    .font(TendType.meta)
                    .foregroundStyle(.red)
                    .lineLimit(3)
                    .textSelection(.enabled)
            }
        }
        .padding(10)
        .background(TendSurfacePalette.workspace(for: colorScheme).opacity(0.7), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(Color.secondary.opacity(0.2), lineWidth: 1)
        )
        .accessibilityElement(children: .contain)
    }
}
