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
    #expect(OnboardingFirstAgent.defaultProgram(preferred: .opencode, installed: [.codex, .opencode]) == .opencode)
    #expect(OnboardingFirstAgent.defaultProgram(preferred: .claude, installed: [.codex, .opencode]) == .codex)
    #expect(OnboardingFirstAgent.defaultProgram(preferred: nil, installed: []) == nil)

    #expect(OnboardingFirstAgent.defaultFolder(workDirectory: " /code/app ", recent: ["/r"], home: "/h") == "/code/app")
    #expect(OnboardingFirstAgent.defaultFolder(workDirectory: "", recent: ["/r"], home: "/h") == "/r")
    #expect(OnboardingFirstAgent.defaultFolder(workDirectory: "", recent: [], home: "/h") == "/h")
}

// MARK: - Who is waiting

@Test func theGuideShowsTheAgentsThatWaitAndPutsThisMacFirst() throws {
    func hosted(_ id: String, state: String, local: Bool = true) throws -> TendHostedAgent {
        let agent = try JSONDecoder().decode(TendAgent.self, from: Data(
            #"{"agent_session_id":"\#(id)","kind":"claude","state":"\#(state)","pane":"%1"}"#.utf8
        ))
        let pane = try JSONDecoder().decode(TendPaneInfo.self, from: Data("""
        {"pane_id":"%1","session_id":"$1","session":"s","window_id":"@1","window_name":"w",
         "window_index":"0","pane_index":"0","current_command":"claude","title":"","current_path":"/tmp"}
        """.utf8))
        let host = TendFleetHostIdentity(alias: local ? "local" : "mini", local: local, state: "online", mode: "control")
        return TendHostedAgent(host: host, agent: agent, pane: pane)
    }

    let here = { (hosted: TendHostedAgent) in hosted.host.local }

    let none = OnboardingAgents([], canAnswer: here)
    #expect(none.running == 0 && none.waiting.isEmpty)

    let quiet = OnboardingAgents([try hosted("a", state: "working"), try hosted("b", state: "stopped")], canAnswer: here)
    #expect(quiet.running == 1 && quiet.waiting.isEmpty)

    let busy = OnboardingAgents([
        try hosted("remote", state: "waiting_input", local: false),
        try hosted("a", state: "waiting_input"),
        try hosted("b", state: "waiting_input"),
        try hosted("c", state: "waiting_input"),
        try hosted("d", state: "working"),
        // A failed agent asks nothing.
        try hosted("e", state: "error"),
    ], canAnswer: here)
    #expect(busy.running == 6)
    #expect(busy.waiting.map(\.agent.agentSessionID) == ["a", "b", "c", "remote"])
    #expect(busy.shown.map(\.agent.agentSessionID) == ["a", "b", "c"])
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
    #expect(english.search("detached   pwd").map(\.id) == ["shell-files"])
    #expect(korean.search("페인 미리보기").contains { $0.id == "explore" })
    #expect(english.search("   ").count == english.lessons.count)
    #expect(english.search("unfindable-term").isEmpty)
    #expect(english.search("keyboard shortcut?").first?.destination == .practice(0))
    #expect(english.search("“No matching panes”").contains { $0.id == "explore" })
    #expect(korean.search("단축키").contains { $0.id == "practice" })
    #expect(korean.search("클릭해서 입력").contains { $0.id == "explore" })
    #expect(korean.search("결과가 안 보여요?").contains { $0.id == "troubleshoot" })
    #expect(korean.search("Build Plan", alternate: english).contains { $0.id == "team" })
    #expect(korean.search("플랜 Build", alternate: english).contains { $0.id == "team" })

    let files = try #require(korean.search("Preview unavailable", alternate: english).first)
    #expect(files.id == "shell-files")
    #expect(files.destination == .section(2))
    #expect(files.detail == "정확한 산출물 확인")
    #expect(korean.search("셸이 사라졌어요", alternate: english).first?.destination == .section(1))
    #expect(english.search("retry failed start").first?.destination == .section(1))
    #expect(english.search("detached pwd").first?.destination == .topic)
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
