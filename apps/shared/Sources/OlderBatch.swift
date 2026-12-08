import SwiftUI

struct TendOlderSelection: Hashable, Sendable {
    let host: String
    let id: String
}

enum TendOlderRequest: Sendable {
    case suggest([TendOlderSelection])
    case preview([TendOlderSelection])
    case previewStale([TurnTriageTarget])
    case confirm([TendOlderOutcome.Target], confirmation: String)

    var wire: [String: Any] {
        switch self {
        case .suggest(let selection):
            return ["action": "suggest", "selection": selection.map { ["host": $0.host, "id": $0.id] }]
        case .preview(let selection):
            return ["action": "preview", "selection": selection.map { ["host": $0.host, "id": $0.id] }]
        case .previewStale(let cards):
            return ["action": "preview_stale", "cards": cards.map(\.wire)]
        case .confirm(let targets, let confirmation):
            return ["action": "confirm", "items": targets.map(\.wire), "confirmation": confirmation]
        }
    }
}

struct TendOlderOutcome: Decodable, Sendable {
    enum Kind: String, Decodable, Sendable, CaseIterable {
        case question, approval, result, fyi

        func countLabel(_ count: Int) -> String {
            switch self {
            case .question: String(localized: "Questions (\(count))")
            case .approval: String(localized: "Approvals (\(count))")
            case .result: String(localized: "Results (\(count))")
            case .fyi: String(localized: "FYIs (\(count))")
            }
        }
    }

    enum Status: String, Decodable, Sendable {
        case eligible, removed, kept, unconfirmed

        var label: String {
            switch self {
            case .eligible: String(localized: "Eligible")
            case .removed: String(localized: "Removed")
            case .kept: String(localized: "Kept")
            case .unconfirmed: String(localized: "Unconfirmed")
            }
        }
    }

    struct Item: Decodable, Identifiable, Sendable {
        let id: String
        let kind: Kind
        let generation: UInt64
        let title: String?
        let status: Status
        let reason: String?
    }

    struct Host: Decodable, Identifiable, Sendable {
        let host: String
        let nodeID: String?
        let items: [Item]

        enum CodingKeys: String, CodingKey { case host, nodeID = "node_id", items }

        var id: String { host }
    }

    struct Target: Sendable {
        let host: String
        let nodeID: String?
        let item: Item

        var wire: [String: Any] {
            var fields: [String: Any] = ["host": host, "item": ["id": item.id, "kind": item.kind.rawValue, "generation": item.generation]]
            fields["node_id"] = nodeID
            return fields
        }
    }

    let hosts: [Host]
    let removed: Int
    let kept: Int
    let unconfirmed: Int
    let confirmation: String?

    var eligible: [Target] {
        hosts.flatMap { host in
            host.items.filter { $0.status == .eligible }.map { Target(host: host.host, nodeID: host.nodeID, item: $0) }
        }
    }
}

struct TendOlderSheet: View {
    let selection: [TendOlderSelection]
    var suggested: TendOlderOutcome? = nil
    var staleCards: [TurnTriageTarget]? = nil
    let perform: @MainActor (TendOlderRequest) async throws -> TendOlderOutcome

    @Environment(\.dismiss) private var dismiss
    @State private var preview: TendOlderOutcome?
    @State private var result: TendOlderOutcome?
    @State private var busy = true
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(staleCards == nil ? String(localized: "Review Older items") : String(localized: "Review Stale items"))
                .font(.headline)
            if let error {
                Text(verbatim: error).foregroundStyle(.secondary)
            }
            if busy {
                ProgressView()
            }
            if let outcome = result ?? preview {
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        ForEach(outcome.hosts) { host in
                            let items = result == nil && staleCards == nil ? host.items.filter { $0.status == .eligible } : host.items
                            if !items.isEmpty {
                                hostRows(host.host, items: items, showReceipts: result != nil || staleCards != nil)
                            }
                        }
                        if result != nil {
                            Text("\(outcome.removed) removed · \(outcome.kept + (preview?.kept ?? 0)) kept")
                            if outcome.unconfirmed > 0 {
                                Text("\(outcome.unconfirmed) unconfirmed")
                            }
                        } else {
                            Text("\(outcome.kept) will be kept.")
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            HStack {
                Button(result == nil ? String(localized: "Cancel") : String(localized: "Done")) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Spacer()
                if result == nil || (result?.unconfirmed ?? 0) > 0, let items = preview?.eligible,
                   let confirmation = preview?.confirmation, !items.isEmpty {
                    Button(error == nil && result == nil ? String(localized: "Close or mark reviewed (\(items.count))") : String(localized: "Retry")) {
                        Task { await submit(items, confirmation: confirmation) }
                    }
                    .disabled(busy)
                }
            }
        }
        .padding(20)
        #if os(macOS)
        .frame(minWidth: 440, minHeight: 260)
        #endif
        .task {
            do {
                if let suggested {
                    preview = suggested
                } else {
                    let request = staleCards.map(TendOlderRequest.previewStale) ?? .preview(selection)
                    preview = try await perform(request)
                }
            } catch {
                self.error = error.localizedDescription
            }
            busy = false
        }
        .interactiveDismissDisabled(busy)
    }

    @ViewBuilder
    private func hostRows(_ host: String, items: [TendOlderOutcome.Item], showReceipts: Bool) -> some View {
        Text(verbatim: host).font(.headline)
        let counts = TendOlderOutcome.Kind.allCases.compactMap { kind -> String? in
            let count = items.filter { $0.kind == kind }.count
            return count > 0 ? kind.countLabel(count) : nil
        }
        Text(verbatim: counts.joined(separator: " · ")).font(.caption)
        ForEach(items) { item in
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: item.title ?? item.id)
                if item.title != nil { Text(verbatim: item.id).font(.caption).foregroundStyle(.secondary) }
                if showReceipts {
                    Text(verbatim: [item.status.label, item.reason].compactMap { $0 }.joined(separator: " · "))
                        .font(.caption)
                }
            }
        }
    }

    private func submit(_ items: [TendOlderOutcome.Target], confirmation: String) async {
        busy = true
        error = nil
        defer { busy = false }
        do {
            result = try await perform(.confirm(items, confirmation: confirmation))
        } catch {
            self.error = error.localizedDescription
        }
    }
}

/// Home receives a signed preview only when this operator can be offered it today.
struct TendOlderSuggestion: View {
    let selection: [TendOlderSelection]
    let perform: @MainActor (TendOlderRequest) async throws -> TendOlderOutcome
    @State private var offer: TendOlderOutcome?
    let review: (TendOlderOutcome) -> Void

    var body: some View {
        VStack(alignment: .leading) {
            if let offer {
                Button("\(offer.eligible.count) Older can be closed safely — Review") {
                    self.offer = nil
                    review(offer)
                }
            }
        }
        .task(id: selection) {
            offer = nil
            guard selection.count >= 5 else { return }
            let result = try? await perform(.suggest(selection))
            if !Task.isCancelled, let result, result.eligible.count >= 5 { offer = result }
        }
    }
}
