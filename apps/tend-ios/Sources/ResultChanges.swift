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
    /// Read the changes as soon as it is shown (a task's own Result);
    /// otherwise only on View changes, so a list of results never asks
    /// every source host for a diff at once (each reads two at a time).
    var autoLoad = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            DecisionCard(decision: decision, project: project)
            if case .result = decision.kind { ResultChanges(decision: decision, autoLoad: autoLoad) }
        }
    }
}

struct ResultChanges: View {
    let decision: PendingDecision
    var autoLoad = true
    @Environment(AppModel.self) private var model

    var body: some View {
        if let key = AppModel.evidenceKey(decision), let entry = model.evidenceEntry(decision) {
            let allowed = model.evidenceAllowed(decision)
            Group {
                if allowed {
                    ResultChangesBox(decision: decision, entry: entry, autoLoad: autoLoad)
                } else {
                    InsetBox { ResultChangesBox.sub(String(localized: "This host is registered in observe mode; its changes are read only under control.")) }
                        .accessibilityIdentifier("resultChangesObserveOnly")
                }
            }
            // Stable while shown: a change of the host's control reads
            // again or drops what was read. The read itself belongs to the
            // model, so leaving the screen never cancels it.
            .task(id: "\(key)\n\(allowed)") {
                if autoLoad { model.loadEvidence(decision) }
            }
        }
    }
}

/// One result's changes, observing only its own entry.
private struct ResultChangesBox: View {
    let decision: PendingDecision
    let entry: EvidenceEntry
    let autoLoad: Bool
    @Environment(AppModel.self) private var model
    @State private var open = false

    var body: some View {
        if !autoLoad, entry.phase == nil {
            Button {
                open = true
                model.loadEvidence(decision)
            } label: {
                Label(String(localized: "View changes"), systemImage: "plusminus")
            }
            .buttonStyle(.bordered)
            .font(TendType.meta.weight(.medium))
            .accessibilityIdentifier("viewChanges")
        } else {
            InsetBox { content(entry.phase) }
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier("resultChanges")
        }
    }

    private var retry: some View {
        Button(String(localized: "Retry")) {
            model.loadEvidence(decision, retry: true)
        }
        .buttonStyle(.bordered)
        .font(TendType.meta.weight(.medium))
        .accessibilityIdentifier("retryChanges")
    }

    @ViewBuilder
    private func content(_ state: EvidenceEntry.Phase?) -> some View {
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
                retry
            }
        case .read(let evidence)?:
            if evidence.available {
                available(evidence)
            } else if evidence.transient {
                // The source host could not serve it just now: its words,
                // and a second read on request.
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    sub(evidence.unavailableText)
                    Spacer(minLength: 4)
                    retry
                }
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

    private func sub(_ text: String) -> some View { Self.sub(text) }

    static func sub(_ text: String) -> some View {
        Text(verbatim: text)
            .font(TendType.meta)
            .foregroundStyle(TendInk.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}
