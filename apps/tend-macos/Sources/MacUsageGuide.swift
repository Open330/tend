import AppKit
import SwiftUI

struct MacUsageGuide: Decodable, Sendable {
    struct Lesson: Decodable, Identifiable, Sendable {
        struct Section: Decodable, Sendable {
            let title: String
            let paragraphs: [String]
        }
        let id: String
        let title: String
        let summary: String
        let sections: [Section]
        let practices: [Practice]?
        let links: [Resource]?
        let related: [String]

        let keywords: [String]

        var searchableText: String {
            let practiceText = (practices ?? []).flatMap { [$0.scenario, $0.question, $0.explanation] + $0.options }
            return ([title, summary] + keywords + sections.flatMap { [$0.title] + $0.paragraphs }
                + practiceText + (links ?? []).map(\.label)).joined(separator: " ")
        }
    }

    struct Practice: Decodable, Sendable {
        let scenario: String
        let question: String
        let options: [String]
        let answer: Int
        let explanation: String
    }

    struct Resource: Decodable, Sendable {
        let label: String
        let url: URL
    }

    static let windowID = "mac-usage-guide"

    func matching(_ query: String, alternate: Self? = nil) -> [Lesson] {
        let tokens = query.split { !$0.isLetter && !$0.isNumber }.map(String.init)
        guard !tokens.isEmpty else { return lessons }
        return lessons.filter { lesson in
            let translated = alternate?.lessons.first { $0.id == lesson.id }
            let text = [lesson.searchableText, translated?.searchableText].compactMap { $0 }.joined(separator: " ")
            return tokens.allSatisfy { text.localizedStandardContains($0) }
        }
    }
    let introduction: String
    let lessons: [Lesson]

    static func load(language: String, bundle: Bundle = .main) throws -> Self {
        let code = language.lowercased().hasPrefix("ko") ? "ko" : "en"
        guard let url = bundle.url(forResource: "MacUsageGuide-\(code)", withExtension: "json") else {
            throw CocoaError(.fileNoSuchFile)
        }
        return try JSONDecoder().decode(Self.self, from: Data(contentsOf: url))
    }
}

@MainActor
private final class MacUsageGuideNavigation: ObservableObject {
    static let shared = MacUsageGuideNavigation()
    @Published var topic: String?
}

struct MacUsageGuideView: View {
    private let guide: MacUsageGuide?
    private let alternate: MacUsageGuide?
    @ObservedObject private var navigation = MacUsageGuideNavigation.shared
    @State private var selection: String?
    @State private var query = ""
    @FocusState private var searchFocused: Bool

    init(language: String = Bundle.main.preferredLocalizations.first ?? "en", initialTopic: String? = nil) {
        guide = try? MacUsageGuide.load(language: language)
        alternate = try? MacUsageGuide.load(language: language.lowercased().hasPrefix("ko") ? "en" : "ko")
        _selection = State(initialValue: initialTopic)
    }

    private var filtered: [MacUsageGuide.Lesson] {
        guide?.matching(query, alternate: alternate) ?? []
    }

    var body: some View {
        if let guide {
            HSplitView {
                VStack(alignment: .leading, spacing: 0) {
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(spacing: 6) {
                            Button {
                                searchFocused = true
                            } label: {
                                Image(systemName: "magnifyingglass")
                            }
                            .buttonStyle(.tendIcon)
                            .keyboardShortcut("f", modifiers: .command)
                            .accessibilityLabel("Focus guide search")
                            .help("Focus guide search (⌘F)")
                            TextField("Search the guide", text: $query)
                                .textFieldStyle(.roundedBorder)
                                .accessibilityLabel("Search the guide")
                                .focused($searchFocused)
                            Text(verbatim: "⌘F")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .accessibilityHidden(true)
                        }
                        Text(verbatim: guide.introduction)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    .padding(12)
                    ScrollView {
                        VStack(spacing: 2) {
                            ForEach(filtered) { lesson in
                                Button {
                                    selection = lesson.id
                                } label: {
                                    Text(verbatim: lesson.title)
                                        .foregroundStyle(.primary)
                                        .fontWeight(selection == lesson.id ? .semibold : .regular)
                                        .multilineTextAlignment(.leading)
                                        .fixedSize(horizontal: false, vertical: true)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .padding(.vertical, 8)
                                        .padding(.horizontal, 10)
                                        .background(
                                            selection == lesson.id ? Color.accentColor.opacity(0.16) : .clear,
                                            in: RoundedRectangle(cornerRadius: 7)
                                        )
                                        .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel(Text(verbatim: lesson.title))
                                .accessibilityAddTraits(selection == lesson.id ? .isSelected : [])
                            }
                        }
                        .padding(.horizontal, 8)
                    }
                    if filtered.isEmpty {
                        Text("No matching topics").foregroundStyle(.secondary).padding(12)
                    }
                }
                .frame(minWidth: 195, idealWidth: 220, maxWidth: 255)

                if let lesson = filtered.first(where: { $0.id == selection }) {
                    ScrollView {
                        lessonContent(lesson, related: lesson.related.compactMap { id in
                            guide.lessons.first { $0.id == id }
                        })
                            .frame(maxWidth: 660, alignment: .leading)
                            .padding(28)
                            .frame(maxWidth: .infinity, alignment: .top)
                    }
                    .id(lesson.id)
                    .frame(minWidth: 400)
                } else {
                    VStack(alignment: .leading, spacing: 10) {
                        if filtered.isEmpty {
                            Text("Try a screen name or a shorter search.")
                            Button("Clear search") { query = "" }
                        } else {
                            Text(verbatim: guide.introduction)
                        }
                    }
                    .padding(28)
                    .frame(minWidth: 400, maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .onAppear { selectAvailableLesson() }
            .onChange(of: query) { _ in selectAvailableLesson() }
            .onChange(of: selection) { id in
                guard let window = NSApp.keyWindow else { return }
                if let lesson = guide.lessons.first(where: { $0.id == id }) {
                    announceGuideMessage(in: window, String(localized: "Guide topic: \(lesson.title)"))
                } else if filtered.isEmpty {
                    announceGuideMessage(in: window, String(localized: "No matching topics"))
                }
            }
            .onReceive(navigation.$topic) { topic in
                guard let topic, guide.lessons.contains(where: { $0.id == topic }) else { return }
                query = ""
                selection = topic
            }
        } else {
            Text("The Mac guide could not be loaded.").padding(28)
        }
    }

    private func selectAvailableLesson() {
        if !filtered.contains(where: { $0.id == selection }) {
            selection = filtered.first?.id
        }
    }

    private func selectTopic(_ id: String) {
        query = ""
        selection = id
    }

    private func lessonContent(_ lesson: MacUsageGuide.Lesson, related: [MacUsageGuide.Lesson]) -> some View {
        VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: lesson.title)
                    .font(TendType.page)
                    .accessibilityAddTraits(.isHeader)
                Text(verbatim: lesson.summary)
                    .foregroundStyle(.secondary)
                if lesson.id == "first-task", related.contains(where: { $0.id == "practice" }) {
                    Button("Practice without a model") {
                        selectTopic("practice")
                    }
                    .buttonStyle(.link)
                    .padding(.top, 4)
                }
            }
            ForEach(Array(lesson.sections.enumerated()), id: \.offset) { _, section in
                VStack(alignment: .leading, spacing: 8) {
                    Text(verbatim: section.title).font(.headline).accessibilityAddTraits(.isHeader)
                    ForEach(section.paragraphs.indices, id: \.self) { index in
                        guideParagraph(section.paragraphs[index]).textSelection(.enabled)
                    }
                }
            }
            if let practices = lesson.practices {
                MacGuidePracticeView(practices: practices)
            }
            if !related.isEmpty {
                Divider()
                Text("Related topics").font(.headline).accessibilityAddTraits(.isHeader)
                ForEach(related) { topic in
                    Button {
                        selectTopic(topic.id)
                    } label: {
                        Text(verbatim: topic.title)
                    }
                    .buttonStyle(.link)
                }
            }
            if let links = lesson.links {
                Divider()
                ForEach(links, id: \.url) { resource in
                    Link(destination: resource.url) {
                        Label {
                            Text(verbatim: resource.label)
                        } icon: {
                            Image(systemName: "arrow.up.right.square")
                        }
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

enum MacGuideInlineText {
    // Match paired delimiters even next to Korean particles, where
    // CommonMark can leave the emphasis markers literal.
    static func format(_ source: String) -> AttributedString {
        let tokens = #/\*\*([^*]+)\*\*|`([^`]+)`/#
        var result = AttributedString()
        var cursor = source.startIndex
        for match in source.matches(of: tokens) {
            result.append(AttributedString(String(source[cursor..<match.range.lowerBound])))
            var span = AttributedString(String(match.output.1 ?? match.output.2 ?? ""))
            span.inlinePresentationIntent = match.output.1 != nil ? .stronglyEmphasized : .code
            result.append(span)
            cursor = match.range.upperBound
        }
        result.append(AttributedString(String(source[cursor...])))
        return result
    }
}

private func guideParagraph(_ source: String) -> Text {
    Text(MacGuideInlineText.format(source))
}

struct MacGuidePracticeProgress {
    private var choices: [Int: Int] = [:]

    var isEmpty: Bool { choices.isEmpty }

    subscript(scenario: Int) -> Int? { choices[scenario] }

    mutating func choose(_ option: Int, for scenario: Int) {
        choices[scenario] = option
    }

    mutating func reset() {
        choices.removeAll()
    }
}

private struct MacGuidePracticeView: View {
    let practices: [MacUsageGuide.Practice]
    @State private var progress = MacGuidePracticeProgress()

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            ForEach(practices.indices, id: \.self) { index in
                let practice = practices[index]
                VStack(alignment: .leading, spacing: 9) {
                    Text(verbatim: practice.scenario).foregroundStyle(.secondary)
                    Text(verbatim: practice.question).font(.headline).accessibilityAddTraits(.isHeader)
                    ForEach(practice.options.indices, id: \.self) { option in
                        Button {
                            progress.choose(option, for: index)
                            announceFeedback(practice, response: option)
                        } label: {
                            HStack(alignment: .top, spacing: 8) {
                                Image(systemName: progress[index] == option ? "largecircle.fill.circle" : "circle")
                                    .accessibilityHidden(true)
                                Text(verbatim: practice.options[option])
                                    .multilineTextAlignment(.leading)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .padding(10)
                            .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 7))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text(verbatim: practice.options[option]))
                        .accessibilityAddTraits(progress[index] == option ? .isSelected : [])
                    }
                    if let response = progress[index] {
                        Text(response == practice.answer ? "Correct" : "Try another option")
                            .font(.headline)
                        guideParagraph(practice.explanation)
                    }
                }
                .padding(14)
                .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 9))
            }
            Button("Reset practice") {
                progress.reset()
                if let window = NSApp.keyWindow {
                    announceGuideMessage(in: window, String(localized: "Practice reset"))
                }
            }
            .buttonStyle(.tendSecondary)
        }
    }

    private func announceFeedback(_ practice: MacUsageGuide.Practice, response: Int) {
        guard let window = NSApp.keyWindow else { return }
        let status = response == practice.answer ? String(localized: "Correct") : String(localized: "Try another option")
        let explanation = String(MacGuideInlineText.format(practice.explanation).characters)
        announceGuideMessage(in: window, "\(status). \(explanation)")
    }
}

@MainActor
private func announceGuideMessage(in window: NSWindow, _ message: String) {
    NSAccessibility.post(
        element: window,
        notification: .announcementRequested,
        userInfo: [
            .announcement: message,
            .priority: NSAccessibilityPriorityLevel.high.rawValue,
        ]
    )
}

struct MacUsageGuideButton: View {
    @Environment(\.openWindow) private var openWindow
    var title: LocalizedStringKey = "Mac Usage Guide…"
    var topic: String?

    var body: some View {
        Button(title) {
            MacUsageGuideNavigation.shared.topic = topic
            openWindow(id: MacUsageGuide.windowID)
        }
    }
}
