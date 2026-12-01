// Your turn's **FYI** group (C1-A): what an asker declared only tells
// (`attention: "fyi"`). Below Your turn, outside its number and every
// badge, as Tend for Mac and the web Home draw it. A row reads like a
// question (its body opens in place) but has no answer box, only Seen;
// opening it never marks it seen.
import SwiftUI

struct FYIGroup: View {
    var excludesOlder = false
    var mine = false
    @Environment(AppModel.self) private var model

    var body: some View {
        let all = model.fyi
        let listed = all.filter { (!excludesOlder || !$0.older) && (!mine || $0.mine) }
        let count = mine ? listed.count : max(0, model.fyiCount - (excludesOlder ? all.count(where: \.older) : 0))
        if count > 0 || !listed.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                Divider()
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Image(systemName: "info.circle").imageScale(.small)
                    Text("FYI").font(TendType.meta.weight(.semibold))
                    Text(verbatim: "\(max(count, listed.count))")
                        .font(TendType.meta)
                        .monospacedDigit()
                        .foregroundStyle(TendInk.tertiary)
                    Spacer(minLength: 4)
                    Text("Not your turn")
                        .font(TendType.meta)
                        .foregroundStyle(TendInk.tertiary)
                        .lineLimit(1)
                }
                .foregroundStyle(TendInk.secondary)
                .accessibilityElement(children: .combine)
                .accessibilityAddTraits(.isHeader)
                .accessibilityIdentifier("fyiHeader")
                ForEach(listed) { decision in
                    FYIRow(decision: decision)
                    LaterButton(card: decision.later)
                }
                if count > listed.count {
                    Text("\(count - listed.count) more not listed")
                        .font(TendType.meta)
                        .foregroundStyle(TendInk.tertiary)
                }
            }
        }
    }
}

/// One FYI: what it says (tap to read it all), who sent it, where and
/// when, and Seen.
struct FYIRow: View {
    let decision: PendingDecision
    @Environment(AppModel.self) private var model
    /// Opened to read the whole body; never marks it seen.
    @State private var open = false

    var body: some View {
        let busy = model.busy.contains(decision.id)
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation(.easeOut(duration: 0.15)) { open.toggle() }
            } label: {
                VStack(alignment: .leading, spacing: 4) {
                    Text(verbatim: decision.title)
                        .font(TendType.cardTitle)
                        .lineLimit(open ? nil : 3)
                        .multilineTextAlignment(.leading)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityIdentifier("fyiTitle")
                    if open, let detail = decision.detail {
                        Text(verbatim: detail)
                            .font(TendType.body)
                            .foregroundStyle(TendInk.secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .foregroundStyle(Color.primary)
            .accessibilityValue(open ? String(localized: "Expanded") : String(localized: "Collapsed"))
            .accessibilityIdentifier("fyiOpen")
            HStack(spacing: 6) {
                if let asker = decision.asker {
                    Text(verbatim: asker).lineLimit(1).truncationMode(.middle)
                }
                Text(verbatim: decision.host).lineLimit(1)
                if let since = decision.since {
                    Text(since, format: .relative(presentation: .numeric, unitsStyle: .abbreviated))
                        .monospacedDigit()
                        .fixedSize()
                }
                Spacer(minLength: 4)
                if busy {
                    ProgressView().controlSize(.small)
                } else {
                    Button("Seen") { Task { await model.seen(decision) } }
                        .buttonStyle(.card)
                        .accessibilityHint(Text("Clear it everywhere; nobody is woken"))
                        .accessibilityIdentifier("seen")
                }
            }
            .font(TendType.meta)
            .foregroundStyle(TendInk.tertiary)
            if let failure = model.failures[decision.id] {
                Label(failure, systemImage: "exclamationmark.circle")
                    .font(TendType.meta)
                    .foregroundStyle(TendPalette.red)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("seenProblem")
            }
        }
        .tendCard(stroke: TendSurface.border)
        .id(decision.id)
        .disabled(busy)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("fyiRow")
    }
}
