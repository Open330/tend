import SwiftUI

struct TurnTriageTarget: Decodable, Hashable, Sendable {
    let authority: String
    let revision: String
    let projectRevision: String?

    enum CodingKeys: String, CodingKey {
        case authority, revision
        case projectRevision = "project_revision"
    }

    var wire: [String: Any] {
        var value = ["authority": authority, "revision": revision]
        value["project_revision"] = projectRevision
        return value
    }
}

struct TurnSnoozeWake: Decodable, Hashable, Sendable {
    let reason: String

    var label: String {
        switch reason {
        case "your_turn": String(localized: "Returned because Your turn changed in this project.")
        case "fyi": String(localized: "Returned because a project FYI changed.")
        case "result": String(localized: "Returned because a project result arrived.")
        case "backlog": String(localized: "Returned because the project backlog changed.")
        case "scheduled": String(localized: "Returned because scheduled project work changed.")
        case "cap": String(localized: "Returned at the deadline or 30-day limit.")
        default: String(localized: "Project snooze ended.")
        }
    }
}

struct TurnTriageReceipt: Decodable, Sendable {
    let authority: String
    let error: String?
}

struct TurnTriageRow: Identifiable {
    let target: TurnTriageTarget
    let title: String
    let canWait: Bool
    var id: String { target.authority }
}

struct TurnTriageSelection: Identifiable {
    let id = UUID()
    let title: String
    let cards: [TurnTriageRow]
}

enum TurnTriageAction: Sendable {
    case waiting(Date)
    case snoozeProject

    func wire(cards: [TurnTriageTarget]) -> [String: Any] {
        let action: Any
        switch self {
        case .waiting(let date):
            action = ["waiting": ["recheck_at": ISO8601DateFormatter().string(from: date)]]
        case .snoozeProject:
            action = "snooze_project"
        }
        return ["cards": cards.map(\.wire), "action": action]
    }
}

typealias PerformTurnTriage = @MainActor ([TurnTriageTarget], TurnTriageAction) async throws -> [TurnTriageReceipt]

struct TurnTriageSheet: View {
    let selection: TurnTriageSelection
    let perform: PerformTurnTriage
    @Environment(\.dismiss) private var dismiss
    @State private var selected: Set<String>
    @State private var recheck = Date().addingTimeInterval(86400)
    @State private var receipts: [String: String] = [:]
    @State private var failure: String?
    @State private var busy = false

    init(selection: TurnTriageSelection, perform: @escaping PerformTurnTriage) {
        self.selection = selection
        self.perform = perform
        _selected = State(initialValue: Set(selection.cards.map(\.id)))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(verbatim: selection.title).font(.headline)
                Spacer()
                Button("Done") { dismiss() }
            }
            if receipts.isEmpty && failure == nil {
                Button(selected.count == selection.cards.count ? String(localized: "Clear selection") : String(localized: "Select all")) {
                    selected = selected.count == selection.cards.count ? [] : Set(selection.cards.map(\.id))
                }
            }
            ScrollView {
                LazyVStack(alignment: .leading) {
                    ForEach(selection.cards) { card in
                        if let receipt = receipts[card.id] {
                            Text(verbatim: "\(card.title) · \(receipt)").font(.callout)
                        } else if receipts.isEmpty && failure == nil {
                            Toggle(isOn: Binding(get: { selected.contains(card.id) }, set: { on in
                                if on { selected.insert(card.id) } else { selected.remove(card.id) }
                            })) { Text(verbatim: card.title) }
                        }
                    }
                }
            }
            if let failure { Text(verbatim: failure).font(.callout) }
            if receipts.isEmpty && failure == nil {
                let picked = selection.cards.filter { selected.contains($0.id) }
                DatePicker("Re-check", selection: $recheck, in: Date()...)
                Button("Waiting on me (outside Tend)") { submit(picked, action: .waiting(recheck)) }
                    .disabled(!picked.contains(where: \.canWait))
                Button("Snooze this project until I’m back") { submit(picked, action: .snoozeProject) }
                    .disabled(!picked.contains { $0.target.projectRevision != nil })
                Text("Returns on project activity, the deadline, or after 30 days.").font(.caption)
            }
            if busy { ProgressView() }
        }
        .padding()
        #if os(macOS)
        .frame(minWidth: 420, minHeight: 360)
        #endif
        .disabled(busy)
        .interactiveDismissDisabled(busy)
    }

    private func submit(_ cards: [TurnTriageRow], action: TurnTriageAction) {
        guard !busy else { return }
        busy = true
        Task {
            defer { busy = false }
            do {
                for start in stride(from: 0, to: cards.count, by: 8) {
                    let end = min(start + 8, cards.count)
                    for receipt in try await perform(cards[start..<end].map(\.target), action) {
                        receipts[receipt.authority] = receipt.error ?? String(localized: "Saved")
                    }
                }
            } catch { failure = error.localizedDescription }
        }
    }
}
