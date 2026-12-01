import AppKit
import SwiftUI

struct MacUsageGuide: Decodable, Sendable {
    struct Lesson: Decodable, Identifiable, Sendable {
        struct Section: Decodable, Sendable {
            let title: String
            let paragraphs: [String]
            let keywords: [String]?

            var searchHeadings: [String] { [title] + (keywords ?? []) }

            var searchableText: String {
                (searchHeadings + paragraphs).joined(separator: " ")
            }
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
            return ([title, summary] + keywords + sections.map(\.searchableText)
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
        let tokens = Self.searchTokens(query)
        guard !tokens.isEmpty else { return lessons }
        return lessons.filter { lesson in
            let translated = alternate?.lessons.first { $0.id == lesson.id }
            let text = [lesson.searchableText, translated?.searchableText].compactMap { $0 }.joined(separator: " ")
            return tokens.allSatisfy { text.localizedStandardContains($0) }
        }
    }
    func matchingSection(in lesson: Lesson, query: String, alternate: Self? = nil) -> Int? {
        let tokens = Self.searchTokens(query)
        guard !tokens.isEmpty else { return nil }

        let queryWords = Set(tokens.map(Self.normalizedWord))
        let translated = alternate?.lessons.first { $0.id == lesson.id }
        var bestMatch: (index: Int, score: Int)?
        for index in lesson.sections.indices {
            var headings = lesson.sections[index].searchHeadings
            var text = lesson.sections[index].searchableText
            if let translated, translated.sections.indices.contains(index) {
                let section = translated.sections[index]
                headings += section.searchHeadings
                text += " " + section.searchableText
            }
            guard tokens.allSatisfy({ text.localizedStandardContains($0) }) else { continue }

            let headingWords = Self.searchTokens(headings.joined(separator: " ")).map(Self.normalizedWord)
            let bodyWords = Self.searchTokens(text).map(Self.normalizedWord)
            // Prefer complete words, especially in titles or task-specific aliases.
            let score = queryWords.intersection(headingWords).count + queryWords.intersection(bodyWords).count
            if bestMatch.map({ score > $0.score }) ?? true {
                bestMatch = (index, score)
            }
        }
        return bestMatch?.index
    }

    private static func normalizedWord(_ word: String) -> String {
        word.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)
    }

    private static func searchTokens(_ query: String) -> [String] {
        query.split { !$0.isLetter && !$0.isNumber }.map(String.init)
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
    @FocusState private var focusedHeading: Int?
    @AccessibilityFocusState private var accessibleHeading: Int?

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
                                .onSubmit {
                                    guard let lesson = filtered.first(where: { $0.id == selection }),
                                          let section = guide.matchingSection(in: lesson, query: query, alternate: alternate)
                                    else { return }
                                    focusSection(section)
                                }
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
                                    VStack(alignment: .leading, spacing: 3) {
                                        Text(verbatim: lesson.title)
                                            .foregroundStyle(.primary)
                                            .fontWeight(selection == lesson.id ? .semibold : .regular)
                                        if let section = guide.matchingSection(in: lesson, query: query, alternate: alternate) {
                                            Text(verbatim: lesson.sections[section].title)
                                                .font(.caption)
                                                .foregroundStyle(.secondary)
                                        }
                                    }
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
                    ScrollViewReader { proxy in
                        let section = guide.matchingSection(in: lesson, query: query, alternate: alternate)
                        ScrollView {
                            lessonContent(lesson, related: lesson.related.compactMap { id in
                                guide.lessons.first { $0.id == id }
                            }, jumpToSection: {
                                proxy.scrollTo($0, anchor: .top)
                                focusSection($0)
                            })
                                .frame(maxWidth: 660, alignment: .leading)
                                .padding(28)
                                .frame(maxWidth: .infinity, alignment: .top)
                        }
                        .onAppear {
                            if let section { proxy.scrollTo(section, anchor: .top) }
                        }
                        .onChange(of: section) { section in
                            proxy.scrollTo(section ?? -1, anchor: .top)
                        }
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

    private func focusSection(_ index: Int) {
        focusedHeading = index
        accessibleHeading = index
    }

    private func lessonContent(
        _ lesson: MacUsageGuide.Lesson,
        related: [MacUsageGuide.Lesson],
        jumpToSection: @escaping (Int) -> Void
    ) -> some View {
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
                if lesson.sections.count > 2 {
                    Menu("Jump to section") {
                        ForEach(Array(lesson.sections.enumerated()), id: \.offset) { index, section in
                            Button { jumpToSection(index) } label: { Text(verbatim: section.title) }
                        }
                    }
                    .menuStyle(.borderlessButton)
                }
            }
            .id(-1)
            ForEach(Array(lesson.sections.enumerated()), id: \.offset) { index, section in
                VStack(alignment: .leading, spacing: 8) {
                    Text(verbatim: section.title)
                        .font(.headline)
                        .focusable()
                        .focused($focusedHeading, equals: index)
                        .accessibilityAddTraits(.isHeader)
                        .accessibilityFocused($accessibleHeading, equals: index)
                    ForEach(section.paragraphs.indices, id: \.self) { index in
                        guideParagraph(section.paragraphs[index]).textSelection(.enabled)
                    }
                }
                .id(index)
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
