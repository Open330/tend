import SwiftUI

struct TendOutsideCard: Hashable, Sendable {
    let authority: String
    let generation: UInt64
    let waiting: Bool
    let canChange: Bool
    let recheckAt: String?

    func wire(recheck: Date?, note: String) -> [String: Any] {
        var request: [String: Any] = ["authority": authority, "generation": generation, "waiting": NSNull()]
        if let recheck {
            var plan = ["recheck_at": ISO8601DateFormatter().string(from: recheck)]
            if !note.isEmpty { plan["note"] = note }
            request["waiting"] = plan
        }
        return request
    }
}

struct TendOutsideAction: View {
    let card: TendOutsideCard
    let perform: @MainActor (TendOutsideCard, Date?, String) async throws -> Void
    @State private var editing = false
    @State private var recheck = Date().addingTimeInterval(86400)
    @State private var note = ""
    @State private var failure: String?
    @State private var busy = false

    var body: some View {
        VStack(alignment: .trailing) {
            if card.waiting {
                if let date = card.recheckAt { Text("Re-check: \(date)").font(.caption) }
                if card.canChange { Button("Return now") { submit(nil) } }
                if let failure { Text(verbatim: failure).font(.caption) }
            } else {
                Button("Waiting on me (outside Tend)") { editing = true }
                    .sheet(isPresented: $editing) {
                        VStack(alignment: .leading, spacing: 16) {
                            Text("Waiting on me (outside Tend)").font(.headline)
                            DatePicker("Re-check", selection: $recheck, in: Date()...)
                            TextField("Optional note", text: $note)
                            if let failure { Text(verbatim: failure).font(.caption) }
                            HStack {
                                Button("Cancel") { editing = false }
                                Button("Save") { submit(recheck) }
                            }
                        }
                        .disabled(busy)
                        .interactiveDismissDisabled(busy)
                        .padding()
                    }
            }
        }
        .buttonStyle(.borderless)
        .disabled(busy)
    }

    private func submit(_ date: Date?) {
        guard !busy else { return }
        busy = true
        failure = nil
        Task {
            defer { busy = false }
            do {
                try await perform(card, date, note)
                editing = false
            } catch { failure = error.localizedDescription }
        }
    }
}
