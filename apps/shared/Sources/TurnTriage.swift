import Combine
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
    var canClose = false
    var stale = false
    var id: String { target.authority }
}

struct TurnTriageSelection: Identifiable {
    let id = UUID()
    let title: String
    let cards: [TurnTriageRow]
    var stale = false
}

enum TurnTriageAction: Sendable {
    case waiting(Date)
    case snoozeProject

    func allows(canWait: Bool) -> Bool {
        switch self {
        case .waiting: return canWait
        case .snoozeProject: return true
        }
    }

    func canRetry(_ shown: TurnTriageTarget, current: TurnTriageTarget) -> Bool {
        guard shown.authority == current.authority, shown.revision == current.revision else { return false }
        switch self {
        case .waiting: return true
        case .snoozeProject: return shown.projectRevision != nil && shown.projectRevision == current.projectRevision
        }
    }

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

typealias RefreshTurnTriage = @MainActor (TurnTriageAction) async throws -> [TurnTriageTarget]

struct TurnTriageUnavailable: LocalizedError {
    var errorDescription: String? { String(localized: "Could not refresh Your turn.") }
}

enum TurnTriageResult: Equatable {
    case saved
    case failed(String)
    case notSent
    case reconcile

    var label: String {
        switch self {
        case .saved: String(localized: "Saved")
        case .failed(let message): String(localized: "Failed: \(message)")
        case .notSent: String(localized: "Not sent")
        case .reconcile: String(localized: "Needs reconciliation")
        }
    }
}

@MainActor
final class TurnTriageProgress: ObservableObject {
    @Published private(set) var results: [String: TurnTriageResult] = [:]
    @Published private(set) var failure: String?

    func run(_ targets: [TurnTriageTarget], action: TurnTriageAction, retry: Bool,
             refresh: RefreshTurnTriage, perform: PerformTurnTriage) async {
        failure = nil
        do {
            var eligible = targets
            if retry {
                let current = try await refresh(action)
                eligible = eligible.filter { shown in
                    let unchanged = current.contains { action.canRetry(shown, current: $0) }
                    if !unchanged { results[shown.authority] = .reconcile }
                    return unchanged
                }
                if eligible.count < targets.count {
                    failure = String(localized: "Some cards changed or left Your turn. Review them before taking another action.")
                }
            }
            for start in stride(from: 0, to: eligible.count, by: 8) {
                let chunk = Array(eligible[start..<min(start + 8, eligible.count)])
                for target in chunk { results[target.authority] = .reconcile }
                let receipts = try await perform(chunk, action)
                let requested = Set(chunk.map(\.authority))
                for receipt in receipts where requested.contains(receipt.authority) {
                    results[receipt.authority] = receipt.error.map(TurnTriageResult.failed) ?? .saved
                }
                if chunk.contains(where: { results[$0.authority] == .reconcile }) {
                    failure = String(localized: "Some cards have no receipt. Retry checks Your turn before sending again.")
                    break
                }
            }
        } catch {
            failure = error.localizedDescription
        }
    }
}

struct TurnTriageSheet: View {
    let selection: TurnTriageSelection
    let refresh: RefreshTurnTriage
    let perform: PerformTurnTriage
    let close: (@MainActor (TendOlderRequest) async throws -> TendOlderOutcome)?
    @Environment(\.dismiss) private var dismiss
    @State private var selected: Set<String>
    @State private var recheck = Date().addingTimeInterval(86400)
    @StateObject private var progress = TurnTriageProgress()
    @State private var submittedAction: TurnTriageAction?
    @State private var busy = false
    @State private var showsClose = false

    init(selection: TurnTriageSelection, refresh: @escaping RefreshTurnTriage,
         close: (@MainActor (TendOlderRequest) async throws -> TendOlderOutcome)? = nil,
         perform: @escaping PerformTurnTriage) {
        self.close = close
        self.selection = selection
        self.refresh = refresh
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
            if submittedAction == nil {
                Button(selected.count == selection.cards.count ? String(localized: "Clear selection") : String(localized: "Select all")) {
                    selected = selected.count == selection.cards.count ? [] : Set(selection.cards.map(\.id))
                }
            }
            ScrollView {
                LazyVStack(alignment: .leading) {
                    ForEach(selection.cards) { card in
                        if submittedAction != nil {
                            let result = progress.results[card.id] ?? .notSent
                            Text(verbatim: "\(card.title) · \(result.label)").font(.callout)
                        } else {
                            Toggle(isOn: Binding(get: { selected.contains(card.id) }, set: { on in
                                if on { selected.insert(card.id) } else { selected.remove(card.id) }
                            })) { Text(verbatim: card.title) }
                        }
                    }
                }
            }
            if let failure = progress.failure { Text(verbatim: failure).font(.callout) }
            if let action = submittedAction {
                let rest = selection.cards.filter { selected.contains($0.id) && progress.results[$0.id] != .saved }
                if !rest.isEmpty {
                    Button("Retry the rest") { submit(rest, action: action, retry: true) }
                }
            } else {
                let picked = selection.cards.filter { selected.contains($0.id) }
                let waiting = picked.filter(\.canWait)
                let snoozable = picked.filter { $0.target.projectRevision != nil }
                DatePicker("Re-check", selection: $recheck, in: Date()...)
                Button("Waiting on me (outside Tend)") {
                    submit(selection.stale ? waiting : picked, action: .waiting(recheck))
                }
                .disabled(waiting.isEmpty)
                Button("Snooze this project until I’m back") {
                    submit(selection.stale ? snoozable : picked, action: .snoozeProject)
                }
                .disabled(snoozable.isEmpty)
                Text("Returns on project activity, the deadline, or after 30 days.").font(.caption)
                if selection.stale, close != nil {
                    Button("Close (dismiss)…") { showsClose = true }
                        .disabled(!picked.contains(where: \.canClose))
                }
            }
            if busy { ProgressView() }
        }
        .padding()
        #if os(macOS)
        .frame(minWidth: 420, minHeight: 360)
        #endif
        .disabled(busy)
        .interactiveDismissDisabled(busy)
        .sheet(isPresented: $showsClose) {
            if let close {
                let targets = selection.cards.filter { selected.contains($0.id) && $0.canClose }.map(\.target)
                TendOlderSheet(selection: [], staleCards: targets, perform: close)
            }
        }
    }

    private func submit(_ cards: [TurnTriageRow], action: TurnTriageAction, retry: Bool = false) {
        guard !busy, !cards.isEmpty else { return }
        if !retry { selected = Set(cards.map(\.id)) }
        busy = true
        submittedAction = action
        Task {
            defer { busy = false }
            await progress.run(cards.map(\.target), action: action, retry: retry, refresh: refresh, perform: perform)
        }
    }
}
