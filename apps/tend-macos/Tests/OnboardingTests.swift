import Foundation
import Testing
@testable import Tend

// MARK: - What's New

private func release(_ version: String, highlights count: Int = 1) -> TendWhatsNew.Release {
    TendWhatsNew.Release(
        version: version,
        highlights: (0..<count).map {
            TendWhatsNew.Highlight(systemImage: "star", title: "\(version) #\($0)", detail: "")
        }
    )
}

@Test func whatsNewListsReleasesSinceTheRecordedVersionNewestFirst() {
    let releases = [release("0.8.51"), release("0.8.53"), release("0.8.52"), release("0.9.0")]

    let pending = TendWhatsNew.releases(after: "0.8.51", through: "0.8.53", in: releases)
    #expect(pending.map(\.version) == ["0.8.53", "0.8.52"])
    // Never a release newer than the running build.
    #expect(!pending.contains { $0.version == "0.9.0" })
    // Capped so a long absence stays a short list.
    #expect(TendWhatsNew.releases(after: "0.1.0", through: "0.9.0", in: releases, limit: 2).map(\.version)
        == ["0.9.0", "0.8.53"])
    #expect(TendWhatsNew.releases(after: "0.8.53", through: "0.8.53", in: releases).isEmpty)
}

@Test func whatsNewSkipsReleasesWithoutHighlights() {
    let releases = [release("0.8.53", highlights: 0), release("0.8.52")]
    #expect(TendWhatsNew.releases(after: "0.8.50", through: "0.8.53", in: releases).map(\.version) == ["0.8.52"])
    #expect(TendWhatsNew.releasesToShow(for: "0.8.53", in: releases).map(\.version) == ["0.8.52"])
    #expect(TendWhatsNew.releasesToShow(for: "0.8.51", in: releases).isEmpty)
}

@Test func whatsNewShipsTheSeededRelease() throws {
    let seeded = try #require(TendWhatsNew.catalog.first { $0.version == "0.8.53" })
    #expect(seeded.highlights.count == 6)
    #expect(Set(seeded.highlights.map(\.id)).count == seeded.highlights.count)
    #expect(OnboardingPreferences.launchPresentation(currentVersion: "0.8.53", completedVersion: "0.8.52")
        == .whatsNew(version: "0.8.53"))
}

// MARK: - Actionable checklist

@Test func checklistOffersInstallCommandsOnlyForWhatIsMissing() {
    #expect(OnboardingChecklist.installCommands(for: nil).tmux == nil)
    #expect(OnboardingChecklist.installCommands(for: nil).agents.isEmpty)

    let nothing = OnboardingChecklist.installCommands(for: [])
    #expect(nothing.tmux?.command == "brew install tmux")
    #expect(nothing.agents.map(\.program) == ["claude", "codex", "agy", "opencode"])
    #expect(nothing.agents.first { $0.program == "agy" }?.command
        == "curl -fsSL https://antigravity.google/cli/install.sh | bash")
    #expect(nothing.agents.first { $0.program == "agy" }?.displayName == "Antigravity CLI (agy)")

    let ready = OnboardingChecklist.installCommands(for: [
        InstalledTool(name: "tmux", path: "/opt/homebrew/bin/tmux", version: nil),
        InstalledTool(name: "codex", path: "/opt/homebrew/bin/codex", version: nil),
    ])
    #expect(ready.tmux == nil)
    #expect(ready.agents.isEmpty)
    // Every offered install names an agent the checklist knows about.
    #expect(OnboardingChecklist.agentInstalls.allSatisfy { InstalledTools.agentPrograms.contains($0.program) })
}

@Test func checklistReadsCodexSignInFromItsAuthFile() {
    let home = "/Users/me"
    let signedIn: (String) -> Bool = { $0 == "/Users/me/.codex/auth.json" }

    #expect(OnboardingChecklist.signInStatus(program: "codex", home: home, environment: [:], fileExists: signedIn) == .ready)
    #expect(OnboardingChecklist.signInStatus(program: "codex", home: home, environment: [:]) { _ in false } == .attention)
    // CODEX_HOME moves the file.
    #expect(OnboardingChecklist.signInStatus(
        program: "codex", home: home, environment: ["CODEX_HOME": "/srv/codex"]
    ) { $0 == "/srv/codex/auth.json" } == .ready)
    // Providers whose sign-in cannot be read from a file are never guessed.
    for program in ["claude", "agy", "opencode"] {
        #expect(OnboardingChecklist.signInStatus(program: program, home: home, environment: [:]) { _ in false } == nil)
    }
    #expect(OnboardingChecklist.signInCommand(program: "codex")?.command == "codex login")
    #expect(OnboardingChecklist.signInCommand(program: "claude") == nil)
}

// MARK: - First agent

@Test func firstAgentExplainsTheFirstThingInTheWay() {
    typealias First = OnboardingFirstAgent
    #expect(First.blocker(isConnected: false, supportsAgentStart: true, installed: [.claude], folderExists: true) == .notConnected)
    #expect(First.blocker(isConnected: true, supportsAgentStart: nil, installed: [.claude], folderExists: true) == .checking)
    #expect(First.blocker(isConnected: true, supportsAgentStart: true, installed: nil, folderExists: true) == .checking)
    #expect(First.blocker(isConnected: true, supportsAgentStart: false, installed: [.claude], folderExists: true) == .daemonTooOld)
    #expect(First.blocker(isConnected: true, supportsAgentStart: true, installed: [], folderExists: true) == .noAgentCLI)
    #expect(First.blocker(isConnected: true, supportsAgentStart: true, installed: [.codex], folderExists: false) == .missingFolder)
    #expect(First.blocker(isConnected: true, supportsAgentStart: true, installed: [.codex], folderExists: true) == nil)
}

@Test func firstAgentDefaultsToTheInstalledDefaultAgentAndWorkFolder() {
    let detected = [
        InstalledTool(name: "tmux", path: "/opt/homebrew/bin/tmux", version: nil),
        InstalledTool(name: "opencode", path: "/opt/homebrew/bin/opencode", version: nil),
        InstalledTool(name: "codex", path: "/opt/homebrew/bin/codex", version: nil),
    ]
    let installed = OnboardingFirstAgent.installedPrograms(in: detected)
    #expect(installed == [.codex, .opencode])
    #expect(OnboardingFirstAgent.installedPrograms(in: nil) == nil)

    #expect(OnboardingFirstAgent.defaultProgram(preferred: .opencode, installed: [.codex, .opencode]) == .opencode)
    #expect(OnboardingFirstAgent.defaultProgram(preferred: .claude, installed: [.codex, .opencode]) == .codex)
    #expect(OnboardingFirstAgent.defaultProgram(preferred: nil, installed: []) == nil)

    #expect(OnboardingFirstAgent.defaultFolder(workDirectory: " /code/app ", recent: ["/r"], home: "/h") == "/code/app")
    #expect(OnboardingFirstAgent.defaultFolder(workDirectory: "", recent: ["/r"], home: "/h") == "/r")
    #expect(OnboardingFirstAgent.defaultFolder(workDirectory: "", recent: [], home: "/h") == "/h")

    #expect(OnboardingFirstAgent.placement(remembered: nil, tmuxInstalled: true) == .newSession)
    #expect(OnboardingFirstAgent.placement(remembered: .splitPane, tmuxInstalled: true) == .newSession)
    #expect(OnboardingFirstAgent.placement(remembered: .native, tmuxInstalled: true) == .native)
    #expect(OnboardingFirstAgent.placement(remembered: .newWindow, tmuxInstalled: false) == .native)
}

// MARK: - Shortcuts card

@Test func onboardingShortcutsComeFromTheCatalog() {
    let highlights = OnboardingShortcuts.highlights()
    // All of them still exist in the ⌘/ catalog; a renamed key fails here.
    #expect(highlights.map(\.keys) == OnboardingShortcuts.highlightedKeys)
    let catalog = TendShortcutCatalog.sections.flatMap(\.entries)
    for entry in highlights {
        #expect(catalog.contains { $0.keys == entry.keys && $0.title == entry.title })
    }
}

// MARK: - Mac Usage Guide

@Test func macUsageGuideShipsBothLanguagesWithMatchingTopicsAndPractices() throws {
    let english = try MacUsageGuide.load(language: "en-US")
    let korean = try MacUsageGuide.load(language: "ko-KR")
    let expected = ["first-task", "practice", "decisions", "explore", "team", "ask", "shell-files", "troubleshoot"]
    #expect(english.lessons.map(\.id) == expected)
    #expect(korean.lessons.map(\.id) == expected)
    #expect(english.introduction != korean.introduction)
    for (source, translated) in zip(english.lessons, korean.lessons) {
        #expect(source.title != translated.title)
        #expect(source.sections.map { $0.paragraphs.count } == translated.sections.map { $0.paragraphs.count })
        let translatedReferences = translated.links?.map { resource in
            resource.url.absoluteString.replacingOccurrences(of: ".ko.md", with: ".md")
        }
        #expect(source.links?.map { $0.url.absoluteString } == translatedReferences)
        #expect(source.related == translated.related)
        #expect(source.related.allSatisfy { expected.contains($0) && $0 != source.id })
        #expect(source.practices?.map(\.answer) == translated.practices?.map(\.answer))
        for lesson in [source, translated] {
            #expect(!lesson.sections.isEmpty)
            #expect(lesson.sections.allSatisfy { !$0.title.isEmpty && !$0.paragraphs.isEmpty })
            for practice in lesson.practices ?? [] {
                #expect(practice.options.indices.contains(practice.answer))
                #expect(practice.options.count == 3)
                #expect(!practice.explanation.isEmpty)
            }
        }
    }
    #expect(english.lessons.first { $0.id == "practice" }?.practices?.count == 3)
}

@Test func macUsageGuideSearchFindsMultiWordAndKoreanQueries() throws {
    let english = try MacUsageGuide.load(language: "en")
    let korean = try MacUsageGuide.load(language: "ko")
    #expect(english.matching("detached   pwd").map(\.id) == ["shell-files"])
    #expect(korean.matching("페인 미리보기").contains { $0.id == "explore" })
    #expect(english.matching("   ").count == english.lessons.count)
    #expect(english.matching("unfindable-term").isEmpty)
    #expect(english.matching("keyboard shortcut?").contains { $0.id == "practice" })
    #expect(english.matching("“No matching panes”").contains { $0.id == "explore" })
    #expect(korean.matching("단축키").contains { $0.id == "practice" })
    #expect(korean.matching("클릭해서 입력").contains { $0.id == "explore" })
    #expect(korean.matching("결과가 안 보여요?").contains { $0.id == "troubleshoot" })
    #expect(korean.matching("Build Plan", alternate: english).contains { $0.id == "team" })
    #expect(korean.matching("플랜 Build", alternate: english).contains { $0.id == "team" })
    let koreanFiles = try #require(korean.lessons.first { $0.id == "shell-files" })
    let section = try #require(korean.matchingSection(in: koreanFiles, query: "Preview unavailable", alternate: english))
    #expect(koreanFiles.sections[section].title == "정확한 산출물 확인")
    #expect(korean.matchingSection(in: koreanFiles, query: "  ", alternate: english) == nil)
    #expect(korean.matchingSection(in: koreanFiles, query: "셸이 사라졌어요", alternate: english) == 1)
    let recovery = try #require(english.lessons.first { $0.id == "troubleshoot" })
    #expect(english.matchingSection(in: recovery, query: "retry failed start") == 1)
}


@Test func macUsageGuideFormatsKoreanControlsBeforeParticles() {
    let text = MacGuideInlineText.format("**탐색**을 열고 `pwd`를 입력합니다.")
    #expect(String(text.characters) == "탐색을 열고 pwd를 입력합니다.")
    #expect(text.runs.contains { $0.inlinePresentationIntent == .stronglyEmphasized })
    #expect(text.runs.contains { $0.inlinePresentationIntent == .code })
}


@Test func macUsageGuidePracticeRetriesAndResetsChoices() {
    var progress = MacGuidePracticeProgress()
    #expect(progress.isEmpty)
    progress.choose(0, for: 0)
    progress.choose(2, for: 1)
    progress.choose(1, for: 0)
    #expect(progress[0] == 1)
    #expect(progress[1] == 2)
    #expect(progress[2] == nil)
    progress.reset()
    #expect(progress.isEmpty)
    #expect(progress[0] == nil)
}
