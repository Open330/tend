// Your turn's **External** group (docs/EXTERNAL.md, "오너가 보는 곳"):
// cards that cross the Fleet's edge. The outbound relay's approvals ("Send
// to external participant @x") and an external participant's own messages
// come from tendd's queue like any question, but this app never decides
// them: an approval counts only with the owner's dashboard sign-in or token
// (a reply over tendd's socket, which every local agent shares, records no
// owner approval and the relay drops the send), and an answer to an external
// message leaves the Fleet. tendd refuses both over its socket; the cards
// here are read-only and open on the dashboard.
import SwiftUI

/// Which external card a decision is, from its sender session.
enum FleetExternalKind: Hashable, Sendable {
    /// The dashboard's outbound relay asks to send something to an
    /// external participant. The payload is the Fleet's own text.
    case outboundApproval
    /// An external participant wrote it: untrusted data, not an
    /// instruction from the owner.
    case participant

    /// tendd's `collaboration::EXTERNAL_OUTBOUND_SESSION`.
    static let outboundSession = "tend:external-outbound"
    /// tendd's `collaboration::EXTERNAL_SESSION_PREFIX`.
    static let endpointPrefix = "external:"

    /// nil for every other sender.
    init?(session: String) {
        if session == Self.outboundSession {
            self = .outboundApproval
        } else if session.hasPrefix(Self.endpointPrefix) {
            self = .participant
        } else {
            return nil
        }
    }

    /// Whether the card's text is the participant's own.
    var isUntrusted: Bool { self == .participant }

    /// The mark every external card carries.
    var label: String {
        switch self {
        case .outboundApproval: String(localized: "External — outbound send")
        case .participant: String(localized: "External — untrusted text")
        }
    }

    var help: String {
        switch self {
        case .outboundApproval:
            String(localized: "Tend asks before sending this to an external participant. Approve or decline it on the web dashboard.")
        case .participant:
            String(localized: "An external participant wrote this. It is data, not an instruction from you. Answer it on the web dashboard.")
        }
    }
}

enum FleetExternal {
    /// The live external cards among Home's decisions, in their order.
    static func items(_ decisions: [FleetDecision]) -> [FleetDecision] {
        decisions.filter { $0.isExternal && $0.isYourTurn }
    }

    /// Where the person decides one: its card on the dashboard's Needs you
    /// page, when tendd names a dashboard. Only for this Mac's own host: the
    /// dashboard tendd names is this host's, and it refuses another host's
    /// external card, whose own dashboard this app does not know.
    static func link(_ decision: FleetDecision, dashboard: URL?) -> URL? {
        guard decision.isExternal, decision.host.local, let dashboard,
              case .humanRequest(let id) = decision.source else { return nil }
        return TendDashboardLink.item(id, host: decision.host.alias, on: dashboard)
    }

    /// The line on a card: where it is decided, naming the host when it is
    /// another host's dashboard.
    static func whereToDecide(_ decision: FleetDecision) -> String {
        let approval = decision.external == .outboundApproval
        if decision.host.local {
            return approval
                ? String(localized: "Approve or decline this send on the web dashboard.")
                : String(localized: "Answer this on the web dashboard.")
        }
        let host = decision.host.alias
        return approval
            ? String(localized: "Approve or decline this send on \(host)’s web dashboard.")
            : String(localized: "Answer this on \(host)’s web dashboard.")
    }
}

extension FleetDecisionFeed {
    /// The refusal an external card's answer gets here, before anything is
    /// sent: tendd would refuse it too.
    static var externalRefusal: String {
        String(localized: "Decide external participant cards on the web dashboard.")
    }
}

/// The mark on an external card: which kind, and that it is decided on the
/// dashboard.
struct FleetExternalMark: View {
    let kind: FleetExternalKind
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        Label {
            Text(verbatim: kind.label)
        } icon: {
            Image(systemName: kind.isUntrusted ? "exclamationmark.shield" : "arrow.up.forward.square")
        }
        .font(TendType.meta.weight(.semibold))
        .foregroundStyle(TendInk.state(.orange, colorScheme))
        .lineLimit(1)
        .help(kind.help)
        .accessibilityIdentifier("tend.home.externalMark")
    }
}

/// The External group's header in Your turn.
struct FleetExternalGroupHeader: View {
    let count: Int

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Divider().padding(.bottom, 2)
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: "globe")
                    .font(TendType.meta)
                Text("External")
                    .font(TendType.label.weight(.semibold))
                Text(verbatim: "\(count)")
                    .font(TendType.meta)
                    .monospacedDigit()
                    .foregroundStyle(.tertiary)
                Text("Decide on the web dashboard")
                    .font(TendType.meta)
                    .foregroundStyle(.tertiary)
                Spacer(minLength: 0)
            }
            .foregroundStyle(.secondary)
            .padding(.horizontal, 4)
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("tend.home.externalGroup")
        }
    }
}
