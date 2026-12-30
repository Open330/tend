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
            ([title, summary] + keywords + sections.map(\.searchableText)
                + (practices ?? []).map(\.searchableText) + (links ?? []).map(\.label)).joined(separator: " ")
        }
    }

    struct Practice: Decodable, Sendable {
        let scenario: String
        let question: String
        let options: [String]
        let answer: Int
        let explanation: String

        var searchableText: String {
            ([scenario, question, explanation] + options).joined(separator: " ")
        }
    }

    struct Resource: Decodable, Sendable {
        let label: String
        let url: URL
    }

    static let windowID = "mac-usage-guide"

    enum Destination: Hashable {
        case topic
        case section(Int)
        case practice(Int)
        case noResults
    }

    struct SearchResult: Identifiable {
        let lesson: Lesson
        let destination: Destination
        var id: String { lesson.id }

        var detail: String? {
            switch destination {
            case .section(let index): lesson.sections[index].title
            case .practice(let index): lesson.practices?[index].question
            default: nil
            }
        }
    }

    func search(_ query: String, alternate: Self? = nil) -> [SearchResult] {
        let tokens = Self.searchTokens(query)
        guard !tokens.isEmpty else { return lessons.map { SearchResult(lesson: $0, destination: .topic) } }
        let queryWords = Set(tokens.map(Self.normalizedWord))
        let phrase = " " + tokens.map(Self.normalizedWord).joined(separator: " ") + " "

        func score(_ text: String, headings: String) -> Int? {
            guard tokens.allSatisfy({ text.localizedStandardContains($0) }) else { return nil }
            let words = Self.searchTokens(text).map(Self.normalizedWord)
            let headingWords = Self.searchTokens(headings).map(Self.normalizedWord)
            let normalizedText = " " + words.joined(separator: " ") + " "
            let phraseBonus = normalizedText.contains(phrase) ? queryWords.count * 2 : 0
            return 1 + phraseBonus + queryWords.intersection(words).count + queryWords.intersection(headingWords).count
        }

        let results: [(result: SearchResult, score: Int)] = lessons.compactMap { lesson in
            let translated = alternate?.lessons.first { $0.id == lesson.id }
            var destination = Destination.topic
            var bestScore = 0
            for (index, section) in lesson.sections.enumerated() {
                let other = translated?.sections.indices.contains(index) == true ? translated?.sections[index] : nil
                let text = section.searchableText + " " + (other?.searchableText ?? "")
                let headings = (section.searchHeadings + (other?.searchHeadings ?? [])).joined(separator: " ")
                if let rank = score(text, headings: headings), rank > bestScore {
                    destination = .section(index)
                    bestScore = rank
                }
            }
            let translatedPractices = translated?.practices ?? []
            for (index, practice) in (lesson.practices ?? []).enumerated() {
                let other = translatedPractices.indices.contains(index) ? translatedPractices[index] : nil
                let text = practice.searchableText + " " + (other?.searchableText ?? "")
                if let rank = score(text, headings: practice.question + " " + (other?.question ?? "")),
                   rank > bestScore {
                    destination = .practice(index)
                    bestScore = rank
                }
            }
            let text = lesson.searchableText + " " + (translated?.searchableText ?? "")
            guard bestScore > 0 || tokens.allSatisfy({ text.localizedStandardContains($0) }) else { return nil }
            return (SearchResult(lesson: lesson, destination: destination), bestScore)
        }
        return results.sorted { $0.score > $1.score }.map(\.result)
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
    @FocusState private var focusedHeading: MacUsageGuide.Destination?
    @AccessibilityFocusState private var accessibleHeading: MacUsageGuide.Destination?

    init(language: String = Bundle.main.preferredLocalizations.first ?? "en", initialTopic: String? = nil) {
        guide = try? MacUsageGuide.load(language: language)
        alternate = try? MacUsageGuide.load(language: language.lowercased().hasPrefix("ko") ? "en" : "ko")
        _selection = State(initialValue: initialTopic)
    }

    private var results: [MacUsageGuide.SearchResult] {
        guide?.search(query, alternate: alternate) ?? []
    }

    var body: some View {
        if let guide {
            let hits = results
            let selectedHit = hits.first { $0.id == selection }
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
                                    focusDestination(selectedHit?.destination ?? .noResults)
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
                            ForEach(hits) { hit in
                                let lesson = hit.lesson
                                Button {
                                    selection = lesson.id
                                } label: {
                                    VStack(alignment: .leading, spacing: 3) {
                                        Text(verbatim: lesson.title)
                                            .foregroundStyle(.primary)
                                            .fontWeight(selection == lesson.id ? .semibold : .regular)
                                        if let detail = hit.detail {
                                            Text(verbatim: detail)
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
                    if hits.isEmpty {
                        Text("No matching topics")
                            .foregroundStyle(.secondary)
                            .padding(12)
                            .focusable()
                            .focused($focusedHeading, equals: .noResults)
                            .accessibilityFocused($accessibleHeading, equals: .noResults)
                    }
                }
                .frame(minWidth: 195, idealWidth: 220, maxWidth: 255)

                if let hit = selectedHit {
                    let lesson = hit.lesson
                    ScrollViewReader { proxy in
                        ScrollView {
                            lessonContent(lesson, related: lesson.related.compactMap { id in
                                guide.lessons.first { $0.id == id }
                            }, jumpToSection: {
                                let destination = MacUsageGuide.Destination.section($0)
                                proxy.scrollTo(destination, anchor: .top)
                                focusDestination(destination)
                            })
                                .frame(maxWidth: 660, alignment: .leading)
                                .padding(28)
                                .frame(maxWidth: .infinity, alignment: .top)
                        }
                        .onAppear {
                            if hit.destination != .topic { proxy.scrollTo(hit.destination, anchor: .top) }
                        }
                        .onChange(of: hit.destination) { destination in
                            proxy.scrollTo(destination, anchor: .top)
                        }
                        .onChange(of: focusedHeading) { destination in
                            if let destination, destination != .noResults {
                                proxy.scrollTo(destination, anchor: .top)
                            }
                        }
                    }
                    .id(lesson.id)
                    .frame(minWidth: 400)
                } else {
                    VStack(alignment: .leading, spacing: 10) {
                        if hits.isEmpty {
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
            .onChange(of: query) { updated in
                if updated.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    selectAvailableLesson()
                } else {
                    selection = results.first?.id
                }
            }
            .onChange(of: selection) { id in
                guard let window = NSApp.keyWindow else { return }
                if let lesson = guide.lessons.first(where: { $0.id == id }) {
                    announceGuideMessage(in: window, String(localized: "Guide topic: \(lesson.title)"))
                } else if hits.isEmpty {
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
        if !results.contains(where: { $0.id == selection }) {
            selection = results.first?.id
        }
    }

    private func selectTopic(_ id: String) {
        query = ""
        selection = id
    }

    private func focusDestination(_ destination: MacUsageGuide.Destination) {
        focusedHeading = destination
        accessibleHeading = destination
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
                    .focusable()
                    .focused($focusedHeading, equals: .topic)
                    .accessibilityAddTraits(.isHeader)
                    .accessibilityFocused($accessibleHeading, equals: .topic)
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
            .id(MacUsageGuide.Destination.topic)
            ForEach(Array(lesson.sections.enumerated()), id: \.offset) { index, section in
                VStack(alignment: .leading, spacing: 8) {
                    Text(verbatim: section.title)
                        .font(.headline)
                        .focusable()
                        .focused($focusedHeading, equals: .section(index))
                        .accessibilityAddTraits(.isHeader)
                        .accessibilityFocused($accessibleHeading, equals: .section(index))
                    ForEach(section.paragraphs.indices, id: \.self) { index in
                        guideParagraph(section.paragraphs[index]).textSelection(.enabled)
                    }
                }
                .id(MacUsageGuide.Destination.section(index))
            }
            if let practices = lesson.practices {
                MacGuidePracticeView(
                    practices: practices, focusedHeading: $focusedHeading, accessibleHeading: $accessibleHeading
                )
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
    let focusedHeading: FocusState<MacUsageGuide.Destination?>.Binding
    let accessibleHeading: AccessibilityFocusState<MacUsageGuide.Destination?>.Binding
    @State private var progress = MacGuidePracticeProgress()

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            ForEach(practices.indices, id: \.self) { index in
                let practice = practices[index]
                VStack(alignment: .leading, spacing: 9) {
                    VStack(alignment: .leading, spacing: 9) {
                        Text(verbatim: practice.scenario).foregroundStyle(.secondary)
                        Text(verbatim: practice.question).font(.headline)
                    }
                    .accessibilityElement(children: .combine)
                    .focusable()
                    .focused(focusedHeading, equals: .practice(index))
                    .accessibilityAddTraits(.isHeader)
                    .accessibilityFocused(accessibleHeading, equals: .practice(index))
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
                .id(MacUsageGuide.Destination.practice(index))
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
    /// Shown instead of the title, which stays as its name.
    var systemImage: String?

    var body: some View {
        Button {
            MacUsageGuideNavigation.shared.topic = topic
            openWindow(id: MacUsageGuide.windowID)
        } label: {
            if let systemImage {
                Label(title, systemImage: systemImage).labelStyle(.iconOnly)
            } else {
                Text(title)
            }
        }
        .help(title)
    }
}
