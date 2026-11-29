// What a reported result changed (APPROACHABLE P3; the web's
// `resultChanges`): a summary line with where it was read, then on request
// the files and the patch. Read once per host and review through the
// dashboard (`GET …/reviews/{id}/evidence`), from the host that holds it.
// Paths and the patch are the host's text, shown verbatim, never Markdown.
import SwiftUI

/// A decision's card, and under a result's card what it changed.
struct DecisionWithChanges: View {
    let decision: PendingDecision
    var project: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            DecisionCard(decision: decision, project: project)
            if case .result = decision.kind { ResultChanges(decision: decision) }
        }
    }
}

struct ResultChanges: View {
    let decision: PendingDecision
    @Environment(AppModel.self) private var model
    @State private var open = false

    var body: some View {
        if let key = AppModel.evidenceKey(decision) {
            let state = model.evidence[key]
            InsetBox { content(state) }
                // Again when the read was dropped (its screen left).
                .task(id: "\(key)\n\(state == nil)") { await model.loadEvidence(decision) }
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier("resultChanges")
        }
    }

    @ViewBuilder
    private func content(_ state: AppModel.EvidenceRead?) -> some View {
        switch state {
        case nil, .loading?:
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                sub(String(localized: "Reading the changes…"))
            }
        case .failed(let why)?:
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                sub(String(localized: "Couldn't read the changes: \(why)"))
                Spacer(minLength: 4)
                Button(String(localized: "Retry")) {
                    Task { await model.loadEvidence(decision, retry: true) }
                }
                .buttonStyle(.bordered)
                .font(TendType.meta.weight(.medium))
                .accessibilityIdentifier("retryChanges")
            }
        case .read(let evidence)?:
            if evidence.available {
                available(evidence)
            } else {
                sub(evidence.unavailableText)
            }
        }
    }

    @ViewBuilder
    private func available(_ evidence: ReviewEvidence) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "plusminus").foregroundStyle(TendInk.secondary)
            Text(verbatim: evidence.summaryText)
                .font(TendType.body.weight(.semibold))
                .monospacedDigit()
                .accessibilityIdentifier("changesSummary")
            if let binary = evidence.binaryText { sub(binary) }
            Spacer(minLength: 4)
            Button(open ? String(localized: "Hide changes") : String(localized: "View changes")) {
                withAnimation { open.toggle() }
            }
            .buttonStyle(.bordered)
            .font(TendType.meta.weight(.medium))
            .accessibilityIdentifier("viewChanges")
        }
        sub(evidence.sourceText(fallbackHost: decision.host))
        if let omitted = evidence.privatePathsText { sub(omitted) }
        if open {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(evidence.files.enumerated()), id: \.offset) { _, file in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Text(verbatim: file.status).foregroundStyle(TendInk.secondary).frame(minWidth: 14, alignment: .leading)
                        Text(verbatim: file.name).frame(maxWidth: .infinity, alignment: .leading)
                        if let counts = file.counts {
                            Text(verbatim: counts).foregroundStyle(TendInk.secondary).monospacedDigit()
                        }
                    }
                    .font(.system(.caption, design: .monospaced))
                    .accessibilityElement(children: .combine)
                }
            }
            .textSelection(.enabled)
            .accessibilityIdentifier("changedFiles")
            if let omitted = evidence.filesOmittedText { sub(omitted) }
            ScrollView([.vertical, .horizontal]) {
                Text(verbatim: evidence.diff)
                    .font(.system(.caption, design: .monospaced))
                    .fixedSize(horizontal: true, vertical: true)
                    .textSelection(.enabled)
                    .padding(8)
            }
            // As tall as the patch, up to the web's 420 points.
            .frame(height: min(420, CGFloat(evidence.diff.split(separator: "\n", omittingEmptySubsequences: false).count) * 16 + 16))
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(TendSurface.workspace, in: RoundedRectangle(cornerRadius: TendSurface.controlRadius, style: .continuous))
            .accessibilityIdentifier("changesPatch")
            if evidence.truncated {
                sub(String(localized: "The diff is cut here; the totals above count every file."))
            }
        }
    }

    private func sub(_ text: String) -> some View {
        Text(verbatim: text)
            .font(TendType.meta)
            .foregroundStyle(TendInk.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}
