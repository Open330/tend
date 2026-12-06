import SwiftUI

/// "Dismiss seen" (`home_dismiss_seen`, tendd's `home_board::dismiss`): fold
/// the Older cards the person has seen until they change, with a receipt
/// per card and Undo. Nothing is answered or closed.
struct TendDismissTarget: Codable, Equatable, Sendable {
    let kind: String
    let id: String
    let revision: String

    var wire: [String: Any] { ["kind": kind, "id": id, "revision": revision] }
}

struct TendDismissReceipt: Decodable, Equatable, Sendable, Identifiable {
    let kind: String
    let rowID: String
    let revision: String
    let status: String
    let title: String?
    let reason: String?

    var id: String { "\(kind):\(rowID)" }

    enum CodingKeys: String, CodingKey {
        case kind, revision, status, title, reason
        case rowID = "id"
    }

    /// One line: what happened to the row, and which row.
    var line: String {
        let word = switch status {
        case "dismissed": String(localized: "Dismissed")
        case "kept": String(localized: "Kept")
        case "restored": String(localized: "Restored")
        default: status
        }
        let name = title ?? rowID
        return reason.map { "\(word) · \(name) — \($0)" } ?? "\(word) · \(name)"
    }
}

struct TendDismissOutcome: Decodable, Equatable, Sendable {
    let batch: String?
    let items: [TendDismissReceipt]
    let dismissed: Int
    let kept: Int
    let restored: Int

    var summary: String {
        if restored > 0 { return String(localized: "\(restored) brought back") }
        return kept > 0
            ? String(localized: "\(dismissed) dismissed until they change · \(kept) kept")
            : String(localized: "\(dismissed) dismissed until they change")
    }
}

enum TendDismissRequest: Sendable {
    case dismiss([TendDismissTarget])
    case undo(batch: String)

    var wire: [String: Any] {
        switch self {
        case .dismiss(let targets): ["action": "dismiss", "targets": targets.map(\.wire)]
        case .undo(let batch): ["action": "undo", "batch": batch]
        }
    }
}

extension FleetTurnSummary.Card {
    /// This card as Dismiss seen names it, when the daemon can take it.
    var dismissTarget: TendDismissTarget? {
        guard older == true, let authority else { return nil }
        return TendDismissTarget(kind: "card", id: authority, revision: revision)
    }
}

/// What the last Dismiss seen (or its Undo) said, kept on Home after the
/// Older fold empties so its receipt and Undo stay in reach.
@MainActor
final class TendDismissSeenModel: ObservableObject {
    @Published private(set) var busy = false
    @Published private(set) var outcome: TendDismissOutcome?
    @Published private(set) var problem: String?

    func run(
        _ request: TendDismissRequest,
        send: @MainActor (TendDismissRequest) async throws -> TendDismissOutcome,
        reload: @MainActor () async -> Void
    ) async {
        guard !busy else { return }
        busy = true
        problem = nil
        defer { busy = false }
        do {
            outcome = try await send(request)
        } catch {
            problem = error.localizedDescription
        }
        await reload()
    }

    func clear() {
        outcome = nil
        problem = nil
    }
}

/// The Dismiss seen button under the Older fold, its receipts and Undo.
struct TendDismissSeenRow: View {
    @ObservedObject var model: TendDismissSeenModel
    let targets: [TendDismissTarget]
    let perform: (TendDismissRequest) -> Void

    var body: some View {
        if !targets.isEmpty || model.outcome != nil || model.problem != nil {
            VStack(alignment: .leading, spacing: 4) {
                if let outcome = model.outcome {
                    Label(outcome.summary, systemImage: "checkmark.circle")
                        .font(.caption)
                        .accessibilityIdentifier("dismissSeenReceipt")
                    ForEach(outcome.items) { item in
                        Text(verbatim: item.line)
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    HStack {
                        if let batch = outcome.batch {
                            Button("Undo") { perform(.undo(batch: batch)) }
                                .accessibilityIdentifier("dismissSeenUndo")
                        }
                        Button("Done") { model.clear() }
                    }
                    .buttonStyle(.tendGhost)
                    .disabled(model.busy)
                }
                if let problem = model.problem {
                    Text(verbatim: problem).font(.caption).foregroundStyle(.red)
                }
                if !targets.isEmpty {
                    Button(model.busy ? String(localized: "Sending…") : String(localized: "Dismiss seen (\(targets.count))")) {
                        perform(.dismiss(targets))
                    }
                    .buttonStyle(.tendGhost)
                    .disabled(model.busy)
                    .help(String(localized: "Fold these Older items until they change. Nothing is answered or closed."))
                    .accessibilityIdentifier("dismissSeenButton")
                }
            }
        }
    }
}
