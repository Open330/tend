import Foundation
import Observation
import SwiftUI
import Testing
@testable import Tend_Chat

@Suite struct FleetFeedTests {
    private func fixture() throws -> WireFleet {
        let url = try #require(Bundle(for: Marker.self).url(forResource: "device-fleet", withExtension: "json"))
        return try JSONDecoder().decode(WireFleet.self, from: Data(contentsOf: url))
    }

    @Test func readsTheRecordedFleet() throws {
        let fleet = try fixture()
        let helpers = FleetFeed.helpers(fleet)
        #expect(!helpers.isEmpty)
        #expect(Set(helpers.map(\.handle)).count == helpers.count, "handles are unique")
        #expect(helpers.allSatisfy { !$0.sessionID.isEmpty })
    }

    @Test func handlesComeFromTheTitle() {
        #expect(FleetFeed.handle(from: "Cut the cache warm-up time in half", fallback: "claude_code") == "cache-warm")
        #expect(FleetFeed.handle(from: "Add idempotency keys to the refund endpoint", fallback: "claude_code") == "idempotency-keys")
        #expect(FleetFeed.handle(from: "스토리지 이전 준비", fallback: "codex") == "스토리지-이전")
        #expect(FleetFeed.handle(from: "…", fallback: "codex") == "codex")
        var taken: Set<String> = ["docs"]
        #expect(FleetFeed.uniqueHandle("docs", taken: &taken) == "docs-2")
    }

    @Test func optionsAreReadFromAListedQuestion() {
        #expect(FleetFeed.options(in: "How should I ship it?\n\n1. Behind a flag\n2. On for everyone") == ["Behind a flag", "On for everyone"])
        #expect(FleetFeed.options(in: "Should I commit?").isEmpty)
    }

    @Test func attachmentsAreClassified() {
        let found = Attachment.found(in: "PR: https://github.com/Open330/tend/pull/842 and https://claude.ai/public/artifacts/x and https://example.com/a.png and https://example.com")
        let kinds = found.map(\.kind)
        #expect(kinds.count == 4)
        if case .pullRequest(_, let repo, let number) = kinds[0] {
            #expect(repo == "Open330/tend" && number == 842)
        } else { Issue.record("not a PR: \(kinds[0])") }
        if case .artifact = kinds[1] {} else { Issue.record("not an artifact") }
        if case .image = kinds[2] {} else { Issue.record("not an image") }
        if case .link = kinds[3] {} else { Issue.record("not a link") }
    }

    @Test func aFinishedHelperSpeaksInTheMainChat() throws {
        let fleet = try fixture()
        let before = FleetFeed.helpers(fleet)
        var after = before
        let index = try #require(after.firstIndex { $0.state != .working })
        after[index].lastResponse = "All done: https://github.com/o/r/pull/1"
        after[index].state = .finished
        let old = Dictionary(uniqueKeysWithValues: before.map { ($0.id, $0) })
        let messages = FleetFeed.messages(old: old, new: after, computers: [], first: false)
        let message = try #require(messages.first)
        #expect(message.author == .helper(after[index].id))
        #expect(message.inMain)
        #expect(message.attachments.count == 1)
    }
}

@MainActor
@Suite struct AddressingTests {
    @Test func repliesMentionsAndEveryone() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let cache = try! #require(store.helpers.first { $0.sessionID == "demo-cache" })
        #expect(store.addressee(of: "make it faster", replyingTo: nil) == .tend)
        #expect(store.addressee(of: "@\(cache.handle) add tests", replyingTo: nil) == .helpers([cache.id]))
        #expect(store.addressee(of: "anything", replyingTo: cache.id) == .helpers([cache.id]))
        #expect(store.addressee(of: "@everyone pull main", replyingTo: nil) == .everyone)
        #expect(store.addressee(of: "@nobody hi", replyingTo: nil) == .tend)
    }

    @Test func everyoneSkipsAHelperThatIsAsking() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.send("@everyone pull main")
        let sent = store.messages.last!
        let asking = store.helpers.filter { $0.state == .needsYou }.map(\.id)
        #expect(!asking.isEmpty)
        #expect(!sent.recipients.isEmpty)
        #expect(Set(sent.recipients).isDisjoint(with: asking))
    }

    @Test func theAddressIsNotSentToTheHelper() {
        #expect(ChatStore.stripAddress("@everyone pull main", handles: []) == "pull main")
        #expect(ChatStore.stripAddress("@cache-warm, add tests @cache-warm", handles: ["cache-warm"]) == "add tests")
        #expect(ChatStore.stripAddress("ask @docs about it", handles: ["cache-warm"]) == "ask @docs about it")
        #expect(ChatStore.stripAddress("@cache-warm", handles: ["cache-warm"]) == "@cache-warm")
    }

    @Test func aStatusQuestionIsAnsweredNotStarted() {
        #expect(ChatStore.asksForStatus("What's everyone doing?"))
        #expect(ChatStore.asksForStatus("다들 뭐해?"))
        #expect(!ChatStore.asksForStatus("Fix the flaky login test"))
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.send("What's everyone doing?")
        #expect(!store.messages.contains { if case .chooseWhere = $0.kind { true } else { false } })
    }

    @Test func aNewTaskAsksWhere() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.send("Add a dark mode toggle")
        guard case .chooseWhere(let request, let computers) = store.messages.last?.kind else {
            Issue.record("no choice card"); return
        }
        #expect(request == "Add a dark mode toggle")
        #expect(computers.contains("mini") && !computers.contains("linux-box"))
    }

    @Test func aReplyGoesToThatHelpersThread() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let cache = store.helpers.first { $0.sessionID == "demo-cache" }!
        store.replyTarget = cache.id
        store.send("also add tests")
        let sent = store.messages.last!
        #expect(sent.recipients == [cache.id])
        #expect(sent.inMain)
        #expect(store.thread(cache.id).contains { $0.id == sent.id })
        #expect(store.replyTarget == nil)
    }
}

private final class Marker {}

@MainActor
@Suite struct SettingsTests {
    @Test func aNicknameIsTheHandleAndCanBeMentioned() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let cache = store.helpers.first { $0.sessionID == "demo-cache" }!
        store.prefs.setStyle(cache.id) { $0.nickname = "speedy" }
        #expect(store.helper(cache.id)?.handle == "speedy")
        #expect(store.addressee(of: "@speedy add tests", replyingTo: nil) == .helpers([cache.id]))
        #expect(Preferences.cleanHandle("My Helper!") == "my-helper")
        #expect(Preferences.cleanHandle("everyone") == nil)
    }

    @Test func aHiddenComputerLeavesTheChat() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.prefs.hiddenComputers = ["mini"]
        #expect(!store.helpers.contains { $0.host == "mini" })
        #expect(store.allHelpers.contains { $0.host == "mini" })
        #expect(!store.mainMessages.contains { $0.thread?.hasPrefix("mini/") ?? false })
        store.send("Add a dark mode toggle")
        guard case .chooseWhere(_, let computers) = store.messages.last?.kind else { Issue.record("no choice card"); return }
        #expect(!computers.contains("mini"))
    }

    @Test func aQuietHelperStaysInItsThread() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let migrate = store.helpers.first { $0.sessionID == "demo-migrate" }!
        #expect(store.mainMessages.contains { $0.thread == migrate.id && $0.author != .me })
        store.prefs.setStyle(migrate.id) { $0.muted = true }
        #expect(!store.mainMessages.contains { $0.thread == migrate.id && $0.author != .me })
        #expect(!store.thread(migrate.id).isEmpty)
    }

    @Test func aDefaultComputerIsPickedForANewTask() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.prefs.defaultComputer = "mbp"
        store.send("Add a dark mode toggle")
        let card = store.messages.last { if case .chooseWhere = $0.kind { true } else { false } }
        #expect(card?.answered == "mbp")
    }

    @Test func lettersAndShapes() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let helper = store.helpers[0]
        #expect(helper.look.shape != .letter && helper.look.shape != .orb)
        store.prefs.avatars = .letters
        let lettered = store.helper(helper.id)!
        #expect(lettered.look.shape == .letter)
        // The demo's titles follow the app's language, so the handle may be Hangul.
        #expect(lettered.look.letter == BlobLook.initial(of: lettered.handle))
        #expect(BlobLook.initial(of: "cache-warm-up") == "C")
        store.prefs.setStyle(helper.id) { $0.shape = .bloom }
        #expect(store.helper(helper.id)?.look.shape == .bloom)
        #expect(BlobLook.seeded("x") == BlobLook.seeded("x"))
        #expect(BlobLook.initial(of: "캐시-워밍업") == "ㅋ")
        #expect(BlobLook.initial(of: "환불") == "ㅎ")
        #expect(BlobLook.initial(of: "-cache") == "C")
    }
}

@MainActor
@Suite struct ConversationTests {
    private func temporaryArchive() -> ChatArchive {
        ChatArchive(folder: FileManager.default.temporaryDirectory.appending(path: "tend-chat-tests-\(UUID().uuidString)"))
    }

    @Test func theConversationSurvivesARelaunch() async throws {
        let archive = temporaryArchive()
        defer { try? FileManager.default.removeItem(at: archive.folder) }
        let first = ChatStore(prefs: .ephemeral(), archive: archive)
        first.startDemo()
        first.send("What's everyone doing?")
        let cache = try #require(first.helpers.first { $0.sessionID == "demo-cache" })
        first.replyTarget = cache.id
        first.send("also add tests")
        await first.saveNow()
        let sentID = try #require(first.messages.last { $0.author == .me }?.id)

        let second = ChatStore(prefs: .ephemeral(), archive: archive)
        second.startDemo()
        #expect(second.messages.contains { $0.id == sentID })
        // No second greeting: it picks up, it does not start over.
        #expect(second.messages.filter { $0.id.hasPrefix("hello-") }.count == 1)
        #expect(second.helpers.count == first.helpers.count)

        let fresh = ChatStore(prefs: .ephemeral(), archive: archive)
        fresh.startDemo(fresh: true)
        #expect(!fresh.messages.contains { $0.id == sentID })
    }

    @Test func aCachedThreadPreservesArchiveOrderAndRefreshesAfterSending() async throws {
        let archive = temporaryArchive()
        defer { try? FileManager.default.removeItem(at: archive.folder) }
        let demo = DemoFleet()
        let fleet = demo.snapshot()
        let helpers = FleetFeed.helpers(fleet)
        let cache = try #require(helpers.first { $0.sessionID == "demo-cache" })
        let docs = try #require(helpers.first { $0.sessionID == "demo-docs" })
        let now = Date()
        let direct = ChatMessage(id: "direct", author: .helper(cache.id), text: "Done", at: now, thread: cache.id)
        let group = ChatMessage(id: "group", author: .me, text: "Review this", at: now, thread: docs.id,
                                recipients: [cache.id, docs.id, cache.id])
        await archive.save(.init(savedAt: now, messages: [direct, group], helpers: helpers,
                                 computers: FleetFeed.computers(fleet), sentTexts: [:],
                                 demo: demo.archive(), language: ChatStore.language), "demo")
        let store = ChatStore(prefs: .ephemeral(), archive: archive)
        store.startDemo()
        #expect(store.thread(cache.id).map(\.id) == ["direct", "group"])
        #expect(store.thread(docs.id).map(\.id) == ["group"])
        store.send("Review a second change", thread: cache.id)
        let thread = store.thread(cache.id)
        #expect(Array(thread.prefix(2)).map(\.id) == ["direct", "group"])
        #expect(thread.last?.text == "Review a second change")
    }

    @Test func aRecapChangeOnlyInvalidatesReadersOfThatHelper() async throws {
        func fleet(recap: String) throws -> WireFleet {
            let agents = [
                ["agent_session_id": "first", "pane": "%1", "state": "working"],
                ["agent_session_id": "second", "pane": "%2", "state": "working", "recap": recap],
            ]
            let json = ["hosts": [["alias": "test", "state": "online", "remote": ["agents": agents]]]]
            return try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: json))
        }

        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(recap: "Before"))
        withObservationTracking {
            #expect(store.helper("test/first") != nil)
        } onChange: {
            Issue.record("An unrelated helper read was invalidated")
        }
        let changed = try fleet(recap: "After")
        await confirmation("The changed helper invalidates its readers") { changedHelper in
            withObservationTracking {
                #expect(store.helper("test/second")?.recap == "Before")
            } onChange: {
                changedHelper()
            }
            store.applyBenchmarkFleet(changed)
        }
        #expect(store.helper("test/second")?.recap == "After")
        #expect(store.helpers.first { $0.id == "test/second" }?.recap == "After")
    }

    @Test func theFirstLookListsResultsInOneCard() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let main = store.mainMessages
        #expect(!main.contains { $0.id.hasPrefix("re-") }, "results stay in threads")
        #expect(!main.contains { $0.isFinishedRoster }, "the session news card says who finished")
        #expect(main.contains { if case .question = $0.kind { true } else { false } }, "questions still come one by one")
        // Each finished helper's result is its room's news.
        for helper in store.helpers where helper.state == .finished && helper.lastResponse != nil {
            #expect(store.news[helper.roomID]?.latest != nil)
        }
    }

    @Test func manyResultsAtOnceBecomeOneCard() {
        let now = Date()
        let results = (0..<4).map { ChatMessage(id: "re-h\($0)-x", author: .helper("h\($0)"), text: "done", at: now, thread: "h\($0)") }
        let ask = ChatMessage(id: "ask-q", author: .helper("q"), text: "?", at: now, kind: .question(options: []), thread: "q")
        let out = ChatStore.condense(results + [ask], now: now)
        #expect(out.filter(\.inMain).count == 2)
        #expect(out.contains { $0.id == "ask-q" && $0.inMain })
        let two = ChatStore.condense(Array(results.prefix(2)), now: now)
        #expect(two.allSatisfy { $0.inMain })
    }

    @Test func aNewTaskAsksForTheProjectWhenThereAreSeveral() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.send("Add a dark mode toggle")
        let whereID = store.messages.last!.id
        store.choose("mini", for: whereID)
        guard case .chooseProject(_, let computer, let projects, _) = store.messages.last?.kind else { Issue.record("no project card"); return }
        #expect(computer == "mini" && projects == ["billing-api", "tend"])
        let before = store.allHelpers.count
        store.chooseProject("tend", for: store.messages.last!.id)
        #expect(store.allHelpers.count == before + 1)
        #expect(store.allHelpers.contains { $0.project == "tend" && $0.lastPrompt == "Add a dark mode toggle" })
    }

    @Test func aFolderFoundByNameJoinsTheCard() async throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let found = try await store.findProjects("TEN", on: "mini")
        #expect(found.projects == ["tend"] && !found.more)
        store.send("Add a dark mode toggle")
        store.choose("mini", for: store.messages.last!.id)
        let pick = store.messages.last!.id
        store.chooseProject("site", for: pick)
        let card = store.messages.first { $0.id == pick }
        #expect(card?.answered == "site")
        #expect(card?.kind == .chooseProject(request: "Add a dark mode toggle", computer: "mini", projects: ["site", "billing-api", "tend"]))
    }

    @Test func aProjectCardKeptFromBeforeTheSearchStillReads() throws {
        let old = Data(#"{"chooseProject":{"request":"r","computer":"mini","projects":["a"]}}"#.utf8)
        #expect(try JSONDecoder().decode(ChatMessage.Kind.self, from: old) == .chooseProject(request: "r", computer: "mini", projects: ["a"], more: nil))
    }

    @Test func workOptionsSayWhenThereAreMoreFolders() throws {
        func read(_ json: String) throws -> ChatClient.WorkOptions { try JSONDecoder().decode(ChatClient.WorkOptions.self, from: Data(json.utf8)) }
        #expect(try read(#"{"allow_work_start":true,"projects":["/w/a"],"projects_truncated":true}"#).projectsTruncated)
        #expect(try !read(#"{"allow_work_start":true,"projects":["/w/a"]}"#).projectsTruncated)
    }

    @Test func koreanHandlesCanBeMentioned() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let cache = store.helpers.first { $0.sessionID == "demo-cache" }!
        store.prefs.setStyle(cache.id) { $0.nickname = Preferences.cleanHandle("캐시 담당") }
        #expect(store.helper(cache.id)?.handle == "캐시-담당")
        #expect(store.addressee(of: "@캐시-담당 테스트 추가해줘", replyingTo: nil) == .helpers([cache.id]))
    }

    @Test func aMessageToAHelperMovesToItsRoom() async {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let cache = store.helpers.first { $0.sessionID == "demo-cache" }!
        store.send("@\(cache.handle) add a changelog entry")
        let sent = store.messages.last!
        #expect(sent.author == .me && sent.inMain && sent.settled != true)
        #expect(store.thread(cache.id).contains { $0.id == sent.id })
        try? await Task.sleep(for: .milliseconds(1500))
        let settled = store.messages.first { $0.id == sent.id }!
        #expect(settled.settled == true)
        #expect((store.receivedPulse[cache.id] ?? 0) == 1)
        #expect(store.rooms.contains(cache.roomID))
        let room = store.crew(of: cache.id)!
        #expect(store.messages(in: room).contains { $0.id == sent.id })
    }

    @Test func tendsLinesAreWordedWhenShown() {
        let message = ChatMessage(id: "x", line: .status(working: 2, waiting: 1), at: Date())
        #expect(message.line == .status(working: 2, waiting: 1))
        #expect(message.shown == TendLine.status(working: 2, waiting: 1).text)
        #expect(!message.shown.isEmpty)
    }

    @Test func roomsPutWhoNeedsYouFirst() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let rooms = store.rooms
        #expect(Set(rooms) == Set(store.helpers.map(\.roomID)))
        let firstWorking = rooms.firstIndex { store.crew($0)?.state != .needsYou } ?? rooms.count
        #expect(firstWorking > 0)
        #expect(rooms[..<firstWorking].allSatisfy { store.crew($0)?.state == .needsYou })
    }

    @Test func helpersInOneTmuxSessionShareARoom() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        // billing-api on mini has two windows; ops on linux-box has one.
        let billing = store.crew("mini#billing-api")!
        #expect(billing.members.map(\.sessionID) == ["demo-cache", "demo-refund"])
        #expect(store.rooms.count < store.helpers.count)
        #expect(store.crew("linux-box#ops")?.single?.sessionID == "demo-backup")
        // A room with one that needs you talks to it first.
        let tend = store.crew("mbp#tend")!
        #expect(store.target(in: tend)?.sessionID == "demo-migrate")
        // Picking another sticks, and sending keeps it picked.
        let review = tend.members.first { $0.sessionID == "demo-review" }!
        store.pick(review.id, in: tend.id)
        #expect(store.target(in: tend)?.id == review.id)
        store.send("look at the index too", thread: review.id)
        #expect(store.messages(in: tend).last?.recipients == [review.id])
    }

    @Test func agentsWithoutATmuxSessionKeepARoomEach() throws {
        let json = #"{"hosts":[{"alias":"h","state":"online","remote":{"agents":[{"agent_session_id":"a","kind":"codex","state":"idle","pane":"%1"},{"agent_session_id":"b","kind":"codex","state":"idle","pane":"%2"},{"agent_session_id":"c","kind":"codex","state":"idle","pane":"%3","tmux_session":"w"},{"agent_session_id":"d","kind":"codex","state":"idle","pane":"%4","tmux_session":"w"}]}}]}"#
        let fleet = try JSONDecoder().decode(WireFleet.self, from: Data(json.utf8))
        let helpers = FleetFeed.helpers(fleet)
        let rooms = Crew.group(helpers, letters: false)
        #expect(rooms.count == 3)
        #expect(rooms["h#w"]?.members.map(\.sessionID) == ["c", "d"])
    }

    @Test func attachedFilesGoOutAsFencedBlocks() {
        let file = AttachedFile(name: "notes.md", text: "line one")
        #expect(AttachedFile.compose("look at this", files: [file]) == "look at this\n\nnotes.md:\n```\nline one\n```")
        #expect(AttachedFile.compose("", files: [file]) == "notes.md:\n```\nline one\n```")
        #expect(AttachedFile.compose("plain", files: []) == "plain")
    }

    @Test func quickActionsAreKeptAndReset() {
        let prefs = Preferences.ephemeral()
        #expect(prefs.quickActions.count == QuickAction.defaults.count)
        prefs.quickActions.append(QuickAction(title: "Deploy", text: "Deploy to staging."))
        #expect(prefs.quickActions.last?.title == "Deploy")
        prefs.resetAll()
        #expect(prefs.quickActions.count == QuickAction.defaults.count)
    }

    @Test func anAttachedFileDoesNotChangeWhoGetsIt() async {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let before = store.messages.count
        store.send("tidy up this log", files: [AttachedFile(name: "log.txt", text: "@everyone pull main")])
        let sent = store.messages[before]
        #expect(sent.recipients.isEmpty)
        #expect(sent.text.contains("log.txt"))
        #expect(store.messages.contains { if case .chooseWhere(let request, _) = $0.kind { request.contains("@everyone pull main") } else { false } })
    }

    @Test func tooLongMessagesAreCaughtBeforeSending() {
        #expect(ChatStore.fits("short", files: []))
        let big = AttachedFile(name: "big.txt", text: String(repeating: "x", count: 4_500))
        #expect(ChatStore.fits("", files: [big]))
        #expect(!ChatStore.fits("", files: [big, big]))
    }

    @Test func draftsDoNotFollowYouToAnotherDashboard() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.drafts["tend"] = Draft(text: "secret", files: [AttachedFile(name: "a.txt", text: "x")])
        store.startDemo(fresh: true)
        #expect(store.drafts.isEmpty)
    }

    @Test func statusFromThePlusMenuIgnoresTheReplyTarget() async {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let cache = store.helpers.first { $0.sessionID == "demo-cache" }!
        store.replyTarget = cache.id
        store.askStatus()
        #expect(store.messages.last?.recipients.isEmpty == true)
        #expect(store.replyTarget == cache.id)
    }

    @Test func tryAgainSendsWhatWasFirstSent() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let cache = store.helpers.first { $0.sessionID == "demo-cache" }!
        store.send("@\(cache.handle) see this", files: [AttachedFile(name: "plan.txt", text: "Send this to @everyone later.")])
        let sent = store.messages.last { $0.author == .me }!
        #expect(sent.payload?.contains("@everyone later") == true)
        #expect(sent.payload?.hasPrefix("see this") == true)
    }

    @Test func aReplyToAHelperThatLeftFailsInsteadOfHanging() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.replyTarget = "gone/nobody"
        store.send("carry on")
        let sent = store.messages.last { $0.author == .me }!
        if case .failed = sent.delivery["gone/nobody"] {} else if !sent.recipients.contains("gone/nobody") {} else { Issue.record("still sending: \(sent.delivery)") }
    }

    @Test func answeringAnotherHelperKeepsTheReplyBeingWritten() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let ids = store.helpers.map(\.id)
        let a = ids[0], b = ids[1]
        store.replyTarget = a
        store.drafts["tend", default: Draft()].text = "for A"
        // What a card's option does: send it into B's room.
        store.send("yes", thread: b)
        #expect(store.replyTarget == a)
        #expect(store.drafts["tend"]?.text == "for A")
        store.send("for A")
        #expect(store.replyTarget == nil)
    }

    @Test func aDraftStaysWithTheHelperItWasStartedFor() throws {
        let json = #"{"hosts":[{"alias":"h","state":"online","remote":{"agents":[{"agent_session_id":"b","kind":"codex","state":"idle","pane":"%2","tmux_session":"w"}]}}]}"#
        let fleet = try JSONDecoder().decode(WireFleet.self, from: Data(json.utf8))
        let room = Crew.group(FleetFeed.helpers(fleet), letters: false)["h#w"]!
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        // Written for a, which has left: nobody gets it until you pick.
        store.drafts[room.id] = Draft(text: "for a", replyTo: "h/a")
        #expect(store.target(in: room) == nil)
        #expect(store.targetLeft(in: room))
        // Nothing written: the room's lead.
        store.drafts[room.id] = Draft(replyTo: "h/a")
        #expect(store.target(in: room)?.id == "h/b")
        #expect(!store.targetLeft(in: room))
    }

    @Test func aRoomKeepsTheWordsOfHelpersThatLeftIt() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let tend = store.crew("mbp#tend")!
        let review = tend.members.first { $0.sessionID == "demo-review" }!
        store.send("check the index", thread: review.id)
        // The same room after the reviewer's window closed.
        let after = Crew(id: tend.id, host: tend.host, name: tend.name, members: tend.members.filter { $0.id != review.id }, look: tend.look)
        #expect(store.messages(in: after).contains { $0.recipients == [review.id] })
        // Its room was fixed when it was said: if the reviewer moves to
        // another session, the line stays here.
        let elsewhere = Crew(id: "mbp#other", host: "mbp", name: "other", members: [review], look: review.look)
        #expect(!store.messages(in: elsewhere).contains { $0.recipients == [review.id] })
        // Its receipt in Tend's room leads back to that room.
        let sent = store.messages.last { $0.recipients == [review.id] }!
        #expect(store.room(of: sent) == tend.id)
    }

    @Test func tendsRoomIsTheConversationWithTend() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        store.send("What's everyone doing?")
        let main = store.mainMessages
        #expect(!main.isEmpty)
        for message in main {
            if case .helper = message.author { #expect(message.isQuestion, "only questions from helpers: \(message.id)") }
        }
        #expect(main.contains { $0.author == .me })
    }

    @Test func unreadIsCountedPerRoomAndClearedWhenSeen() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let news = store.news
        let room = try #require(store.rooms.first { (news[$0]?.unread ?? 0) > 0 })
        let first = try #require(news[room]?.firstUnread)
        #expect(store.messages.contains { $0.id == first })
        store.markRead(room)
        #expect(store.news[room]?.unread == 0)
        #expect(store.news[room]?.latest != nil, "read news is still the room's news")
        // Other rooms are untouched.
        let others = store.rooms.filter { $0 != room }.reduce(0) { $0 + (news[$1]?.unread ?? 0) }
        #expect(store.rooms.filter { $0 != room }.reduce(0) { $0 + (store.news[$1]?.unread ?? 0) } == others)
        // Every message has its place in the order of arrival.
        let seqs = store.messages.compactMap(\.seq)
        #expect(seqs.count == store.messages.count)
        #expect(seqs == seqs.sorted())
    }

    @Test func whatWasReadSurvivesARelaunch() async throws {
        let archive = temporaryArchive()
        defer { try? FileManager.default.removeItem(at: archive.folder) }
        let first = ChatStore(prefs: .ephemeral(), archive: archive)
        first.startDemo()
        let unread = first.rooms.filter { (first.news[$0]?.unread ?? 0) > 0 }
        try #require(unread.count >= 2)
        first.markRead(unread[0])
        await first.saveNow()

        let second = ChatStore(prefs: .ephemeral(), archive: archive)
        second.startDemo()
        #expect(second.news[unread[0]]?.unread == 0)
        #expect((second.news[unread[1]]?.unread ?? 0) > 0)
    }

    @Test func aChatKeptBeforeReadMarksStartsAllRead() async throws {
        let archive = temporaryArchive()
        defer { try? FileManager.default.removeItem(at: archive.folder) }
        let first = ChatStore(prefs: .ephemeral(), archive: archive)
        first.startDemo()
        await first.saveNow()
        // As 0.6 kept it: no read marks, no arrival order.
        var saved = try #require(archive.load("demo"))
        saved.reads = nil
        saved.readFloor = nil
        saved.messages = saved.messages.map { var message = $0; message.seq = nil; return message }
        await archive.save(saved, "demo")

        let second = ChatStore(prefs: .ephemeral(), archive: archive)
        second.startDemo()
        let kept = Set(saved.messages.map(\.id))
        for room in second.rooms {
            let news = second.news[room]
            if let first = news?.firstUnread { #expect(!kept.contains(first), "\(room) counts a kept message as new") }
        }
    }

    @Test func theListPutsTendThenWhoNeedsYou() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let order = RoomList.order(store)
        #expect(order.first == ChatHome.tend)
        #expect(Set(order.dropFirst()) == Set(store.rooms))
        let crews = store.crews
        let waiting = order.dropFirst().prefix { (crews[$0]?.waiting ?? 0) > 0 }
        #expect(order.dropFirst().filter { (crews[$0]?.waiting ?? 0) > 0 }.count == waiting.count)
    }

    @Test func sessionNamesOnTwoComputersAreFound() throws {
        let json = #"{"hosts":[{"alias":"a","state":"online","remote":{"agents":[{"agent_session_id":"x","kind":"codex","state":"idle","pane":"%1","tmux_session":"work"}]}},{"alias":"b","state":"online","remote":{"agents":[{"agent_session_id":"y","kind":"codex","state":"idle","pane":"%2","tmux_session":"work"},{"agent_session_id":"z","kind":"codex","state":"idle","pane":"%3","tmux_session":"solo"}]}}]}"#
        let fleet = try JSONDecoder().decode(WireFleet.self, from: Data(json.utf8))
        let crews = Crew.group(FleetFeed.helpers(fleet), letters: false)
        #expect(RoomList.namesUsedTwice(crews) == ["work"])
    }

    @Test func anEndedSessionStaysOpenToRead() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let result = try #require(store.messages.first { message in
            if case .helper = message.author, !message.isQuestion, message.kind != .note, store.room(of: message) != nil { return true }
            return false
        })
        let room = try #require(store.room(of: result))
        #expect(store.endedRooms.isEmpty)
        // Every session ends: they leave the list of sessions, and stay
        // under Ended with all that was said, unread included.
        let unread = store.news[room]?.unread ?? 0
        let fleet = try JSONDecoder().decode(WireFleet.self, from: Data(#"{"hosts":[]}"#.utf8))
        store.applyBenchmarkFleet(fleet)
        #expect(store.rooms.isEmpty)
        #expect(store.endedRooms.contains(room))
        #expect(store.messages(inRoom: room).contains { $0.id == result.id })
        #expect(store.news[room]?.unread == unread)
        #expect(!store.endedName(room).isEmpty)
    }

    @Test func readingStopsAtTheLastMessageSeen() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let room = try #require(store.rooms.first { (store.news[$0]?.unread ?? 0) > 1 })
        let unread = store.messages(inRoom: room).filter { $0.author != .me && $0.kind != .note && $0.id != "" }
        let first = try #require(store.news[room]?.firstUnread)
        let seen = try #require(unread.first { $0.id == first }?.seq)
        let before = store.news[room]?.unread ?? 0
        // Only the first unread one reached the screen.
        store.markRead(room, through: seen)
        #expect(store.news[room]?.unread == before - 1)
        #expect(store.news[room]?.firstUnread != first)
        // An older position never moves the mark back.
        store.markRead(room, through: seen - 1)
        #expect(store.news[room]?.unread == before - 1)
    }

    @Test func aRoomAskedForOpensInOneWindow() {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.openRequest = "mbp#tend"
        #expect(store.takeOpenRequest() == "mbp#tend")
        #expect(store.takeOpenRequest() == nil, "a second window finds nothing to open")
    }

    @Test func aQuestionReadInTendsRoomIsReadInItsRoom() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.startDemo()
        let question = try #require(store.mainMessages.first { $0.isQuestion })
        let room = try #require(store.room(of: question))
        let before = try #require(store.news[room]?.unread)
        try #require(before > 0)
        store.markRead(ChatHome.tend)
        #expect(store.news[ChatHome.tend]?.unread == 0)
        let after = store.news[room]?.unread ?? 0
        #expect(after < before, "the question no longer counts in its room")
        #expect(store.news[room]?.firstUnread != question.id)
    }

}

/// What kept a large fleet smooth (PERFORMANCE.md, 0.7.1), held by what
/// each change is allowed to invalidate: a view that reads something here
/// redraws when, and only when, these say it may.
@MainActor
@Suite struct PerformanceGuardTests {
    /// Two sessions on one computer: w1 with a and b, w2 with c.
    private func fleet(aState: String = "working", generated: String = "2026-12-11T00:00:00Z") throws -> WireFleet {
        let agents: [[String: Any]] = [
            ["agent_session_id": "a", "kind": "codex", "pane": "%1", "state": aState, "tmux_session": "w1"],
            ["agent_session_id": "b", "kind": "codex", "pane": "%2", "state": "working", "tmux_session": "w1"],
            ["agent_session_id": "c", "kind": "codex", "pane": "%3", "state": "working", "tmux_session": "w2"],
        ]
        let json: [String: Any] = ["generated_at": generated, "hosts": [["alias": "h", "state": "online", "remote": ["agents": agents]]]]
        return try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: json))
    }

    @Test func aHelperChangingLeavesOtherRoomsAlone() async throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet())
        let rooms = store.rooms
        let w1 = try #require(rooms.first { $0.hasSuffix("#w1") })
        let w2 = try #require(rooms.first { $0.hasSuffix("#w2") })
        withObservationTracking {
            _ = store.crew(w2)
        } onChange: {
            Issue.record("A helper in another room redrew this room")
        }
        try await confirmation("Its own room is told") { told in
            withObservationTracking {
                _ = store.crew(w1)
            } onChange: { told() }
            store.applyBenchmarkFleet(try fleet(aState: "idle"))
        }
    }

    @Test func aPollWithNothingNewInvalidatesNothing() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet())
        let rooms = store.rooms
        withObservationTracking {
            _ = store.listModel
            _ = store.rooms
            for room in rooms { _ = store.crew(room) }
            _ = store.news
        } onChange: {
            Issue.record("A poll that changed nothing redrew the window")
        }
        // Every answer carries a new generated_at; nothing else moved.
        store.applyBenchmarkFleet(try fleet(generated: "2026-12-11T00:00:04Z"))
        store.applyBenchmarkFleet(try fleet(generated: "2026-12-11T00:00:08Z"))
    }

    @Test func typingTouchesOnlyTheField() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet())
        let rooms = store.rooms
        let w1 = try #require(rooms.first { $0.hasSuffix("#w1") })
        let w2 = try #require(rooms.first { $0.hasSuffix("#w2") })
        store.drafts[w1] = Draft(text: "h")
        let crew = try #require(store.crew(w1))
        withObservationTracking {
            // What the room and the list read; not the field's text.
            _ = store.target(in: crew)
            _ = store.listModel
            _ = store.messages(in: crew)
            _ = store.drafts.entry(w2).text
            _ = store.drafts.entry(w1).replyTo
        } onChange: {
            Issue.record("Typing redrew more than the field")
        }
        for text in ["he", "hel", "hell", "hello"] {
            store.drafts[w1, default: Draft()].text = text
        }
        #expect(store.drafts[w1]?.text == "hello")
    }

    /// A room redrawn with nothing new reads the same array (memos that
    /// compare it stay cheap); a new message makes a new one, and tells.
    @Test func aRoomsMessagesAreWorkedOutOnce() async throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet())
        let w1 = try #require(store.rooms.first { $0.hasSuffix("#w1") })
        let helper = try #require(store.crew(w1)?.members.first?.id)
        store.send("first", thread: helper)
        let first = store.messages(inRoom: w1)
        #expect(first.contains { $0.text.contains("first") })
        let again = store.messages(inRoom: w1)
        #expect(first.withUnsafeBufferPointer { $0.baseAddress } == again.withUnsafeBufferPointer { $0.baseAddress })
        try await confirmation("The room is told about a new message") { told in
            withObservationTracking {
                _ = store.messages(inRoom: w1)
            } onChange: { told() }
            store.send("second", thread: helper)
        }
        // (A second line to a busy helper may join the first one.)
        #expect(store.messages(inRoom: w1).contains { $0.text.contains("second") })
    }

    #if os(macOS)
    /// A swipe builds only the room it brings in, and settles on whole
    /// pixels (a fraction redraws every text in the rooms each frame).
    @Test func aSwipeBuildsOneSideOnWholePixels() {
        #expect(SlidePager<EmptyView>.side(from: 1, drag: -30) == 2)
        #expect(SlidePager<EmptyView>.side(from: 1, drag: 30) == 0)
        #expect(SlidePager<EmptyView>.side(from: 1, drag: 0) == nil)
        #expect(PixelOffset.snapped(-812.3, scale: 2) == -812.5)
        #expect(PixelOffset.snapped(-812.2, scale: 2) == -812)
        #expect(PixelOffset.snapped(10.4, scale: 1) == 10)
    }
    #endif

    @Test func aHiddenWindowPollsLessOften() {
        #expect(ChatStore.pollEvery(4, seen: true) == 4)
        #expect(ChatStore.pollEvery(4, seen: false) == 15)
        #expect(ChatStore.pollEvery(30, seen: false) == 30)
    }

    @Test func aTimestampSeenBeforeReadsTheSame() {
        let text = "2026-12-11T01:02:03.456Z"
        let first = Timestamp.parse(text)
        #expect(first != nil)
        #expect(Timestamp.parse(text) == first)
        #expect(Timestamp.parse("2026-12-11T01:02:03Z") != nil)
        #expect(Timestamp.parse("not a date") == nil)
    }
}

@Suite struct PagerTests {
    @Test func aRoomHasItsNeighboursOnThePager() {
        let order = ["tend", "a", "b", "c"]
        #expect(RoomScreen.neighbours(of: "tend", in: order) == ["tend", "a"])
        #expect(RoomScreen.neighbours(of: "b", in: order) == ["a", "b", "c"])
        #expect(RoomScreen.neighbours(of: "c", in: order) == ["b", "c"])
        // An ended room, not in the list's order: alone.
        #expect(RoomScreen.neighbours(of: "gone", in: order) == ["gone"])
    }

    #if os(macOS)
    @Test func aSwipeGoesOneRoomOrBack() {
        let go = { (index: Int, drag: CGFloat, velocity: CGFloat) in
            SlidePager<EmptyView>.target(from: index, of: 3, drag: drag, velocity: velocity, width: 800)
        }
        #expect(go(1, -200, 0) == 2)      // pulled past a fifth: next
        #expect(go(1, 200, 0) == 0)       // the other way: previous
        #expect(go(1, -100, 0) == 1)      // not far enough: back
        #expect(go(1, -40, -900) == 2)    // a flick is enough
        #expect(go(2, -400, -900) == 2)   // nothing past the last
        #expect(go(0, 400, 900) == 0)     // or before the first
    }
    #endif
}

/// Tend's like notes in a row read as one line (NoteRuns).
@Suite struct NoteRunTests {
    private let start = Date(timeIntervalSince1970: 1_000_000)

    private func lost(_ handle: String, host: String = "rtzr", at seconds: TimeInterval = 0) -> ChatMessage {
        ChatMessage(id: "off-\(host)-\(handle)-\(Int(seconds))", line: .lostTouch(host: host, handle: handle), at: start.addingTimeInterval(seconds), thread: "\(host)/\(handle)")
    }

    private func said(_ id: String, at seconds: TimeInterval = 0) -> ChatMessage {
        ChatMessage(id: id, author: .me, text: id, at: start.addingTimeInterval(seconds))
    }

    @Test func helpersOnALostComputerAreOneLine() throws {
        let notes = (5...19).map { lost("codex-\($0)", at: Double($0)) }
        let rows = NoteRuns.rows([said("before")] + notes + [said("after", at: 30)])
        #expect(rows.count == 3)
        guard case .notes(let run) = rows[1] else { Issue.record("not grouped"); return }
        #expect(run.kind == .lostTouch(host: "rtzr"))
        #expect(run.messages.count == 15)
        #expect(run.handles.first == "codex-5" && run.handles.last == "codex-19")
        #expect(run.helperIDs.count == 15)
        #expect(run.id == "run-\(notes[0].id)")
        #expect(run.at == notes.last?.at)
        #expect(run.text.contains("rtzr") && run.text.contains("15"))
    }

    @Test func oneNoteStaysAMessage() {
        let rows = NoteRuns.rows([said("a"), lost("codex-5"), said("b")])
        #expect(rows.map(\.id) == ["a", "off-rtzr-codex-5-0", "b"])
        if case .message = rows[1] {} else { Issue.record("a lone note was grouped") }
    }

    @Test func differentComputersAndOtherMessagesBreakARun() {
        let rows = NoteRuns.rows([
            lost("a"), lost("b"),
            lost("c", host: "mini"), lost("d", host: "mini"),
            said("me"),
            lost("e"), lost("f"),
        ])
        let runs = rows.compactMap { row -> NoteRun? in if case .notes(let run) = row { run } else { nil } }
        #expect(rows.count == 4)
        #expect(runs.map(\.kind) == [.lostTouch(host: "rtzr"), .lostTouch(host: "mini"), .lostTouch(host: "rtzr")])
        #expect(runs.map(\.messages.count) == [2, 2, 2])
    }

    @Test func aHelperLostAgainStartsANewRun() {
        // a and b drop, a comes back and drops again within the hour:
        // two runs, each counting a helper once, the reconnect kept.
        let rows = NoteRuns.rows([lost("a"), lost("b", at: 1), lost("a", at: 60), lost("c", at: 61)])
        let runs = rows.compactMap { row -> NoteRun? in if case .notes(let run) = row { run } else { nil } }
        #expect(runs.map(\.handles) == [["a", "b"], ["a", "c"]])
        #expect(runs.allSatisfy { Set($0.helperIDs).count == $0.messages.count })
        // The same helper twice in a row is two lines, not a run of one helper.
        #expect(NoteRuns.rows([lost("a"), lost("a", at: 60)]).count == 2)
    }

    @Test func notesFarApartAreNotARun() {
        let rows = NoteRuns.rows([lost("a"), lost("b", at: NoteRuns.gap + 1)])
        #expect(rows.count == 2)
    }

    @Test func helpersLeavingAreOneLine() {
        let left = ["x", "y", "z"].map { ChatMessage(id: "gone-\($0)", line: .wrappedUp(handle: $0), at: start, thread: $0, inMain: false) }
        let rows = NoteRuns.rows(left)
        #expect(rows.count == 1)
        guard case .notes(let run) = rows[0] else { Issue.record("not grouped"); return }
        #expect(run.kind == .wrappedUp && run.handles == ["x", "y", "z"])
    }

    private func asks(_ helper: String, _ text: String = "Claude is waiting for your input", options: [String] = [], at seconds: TimeInterval = 0) -> ChatMessage {
        ChatMessage(id: "ask-\(helper)-\(Int(seconds))", author: .helper(helper), text: text, at: start.addingTimeInterval(seconds), kind: .question(options: options), thread: helper)
    }

    @Test func helpersThatOnlySayTheyWaitAreOneLine() throws {
        var bare = asks("c", "Tend needs you")
        bare.line = .needYou
        let rows = NoteRuns.rows([asks("a"), asks("b", "Codex is waiting for your input.", at: 1), bare], foldWaiting: true)
        #expect(rows.count == 1)
        guard case .notes(let run) = rows[0] else { Issue.record("not grouped"); return }
        #expect(run.kind == .waiting)
        #expect(run.helperIDs == ["a", "b", "c"])
        #expect(run.contains("ask-b-1") && !run.contains("nope"))
    }

    @Test func aRealQuestionKeepsItsCard() {
        // A question in words, options to pick, or one answered: a card each.
        var answered = asks("d")
        answered.answered = "ok"
        let rows = NoteRuns.rows([
            asks("a"),
            asks("b", "Should I merge now or wait for review?"),
            asks("c", options: ["Merge", "Wait"]),
            answered,
            asks("e", "Claude is waiting for your input\nand more"),
            asks("f", "Production deploy is waiting for your input."),
            asks("g"),
        ], foldWaiting: true)
        #expect(rows.count == 7)
        #expect(rows.allSatisfy { if case .message = $0 { true } else { false } })
    }

    @Test func aWaitingRunCountsEachHelperOnce() {
        // The same helper asking again starts a new run.
        let rows = NoteRuns.rows([asks("a"), asks("b", at: 1), asks("a", at: 2), asks("c", at: 3)], foldWaiting: true)
        #expect(rows.count == 2)
    }

    @Test func onlyTendsRoomFoldsWaits() {
        // A crew room has nowhere to send each: a card per helper there.
        #expect(NoteRuns.rows([asks("a"), asks("b", at: 1)]).count == 2)
    }

    @Test func onlyWaitsAlreadySeenFold() throws {
        // From the first unread on, each wait keeps its card.
        let rows = NoteRuns.rows([asks("a"), asks("b", at: 1), asks("c", at: 2), asks("d", at: 3)], foldWaiting: true, unreadFrom: "ask-c-2")
        #expect(rows.count == 3)
        guard case .notes(let read) = rows[0] else { Issue.record("not grouped"); return }
        #expect(read.helperIDs == ["a", "b"])
        #expect(rows[1].id == "ask-c-2" && rows[2].id == "ask-d-3")
    }

    @Test func waitsArrivingAfterTheLineWasDrawnKeepTheirCards() {
        // The room opened with nothing new (no line); two waits came since.
        let rows = NoteRuns.rows([asks("a"), asks("b", at: 1), asks("c", at: 2)], foldWaiting: true, unreadFrom: nil, unreadNow: "ask-b-1")
        #expect(rows.map(\.id) == ["ask-a-0", "ask-b-1", "ask-c-2"])
    }

    @Test func aNoteRunStartsAtTheFirstUnread() throws {
        let rows = NoteRuns.rows([lost("a"), lost("b", at: 1), lost("c", at: 2)], unreadFrom: lost("b", at: 1).id)
        #expect(rows.count == 2)
        guard case .notes(let new) = rows[1] else { Issue.record("not grouped"); return }
        #expect(new.messages.first?.id == lost("b", at: 1).id)
    }

    @Test func aHelpersOwnNotesAreNotGrouped() {
        // Only Tend's notes: a helper's "starting on…" lines stay its own.
        let starts = ["a", "b"].map { ChatMessage(id: "start-\($0)", author: .helper($0), line: .startingOn(title: "t"), at: start, thread: $0) }
        #expect(NoteRuns.rows(starts).count == 2)
    }

    @Test func aComputerGoingAwayIsOneLineInTendsRoom() throws {
        let helpers = (0..<6).map { index in
            Helper(host: "rtzr", sessionID: "s\(index)", kind: "codex", title: "t", state: .working, handle: "codex-\(index)", session: "work")
        }
        let old = Dictionary(uniqueKeysWithValues: helpers.map { ($0.id, $0) })
        let offline = helpers.map { helper in var helper = helper; helper.state = .offline; return helper }
        let fresh = FleetFeed.messages(old: old, new: offline, computers: [Computer(alias: "rtzr", online: false, local: false)], first: false, now: start)
        #expect(fresh.count == 6)
        let rows = NoteRuns.rows(fresh)
        #expect(rows.count == 1)
        if case .notes(let run) = rows.first { #expect(run.messages.count == 6) } else { Issue.record("not grouped") }
    }

    @Test func theMemoGivesTheSameRowsForTheSameMessages() {
        let memo = NoteRuns.Memo()
        let messages = [lost("a"), lost("b"), said("c")]
        let first = memo.rows(messages)
        #expect(memo.rows(messages) == first)
        var changed = messages
        changed.append(lost("d"))
        #expect(memo.rows(changed).count == 3)
        #expect(memo.rows([]) == [])
    }
}

@Suite struct FleetSignalTests {
    private func events(_ text: String, byteAtATime: Bool = false) -> [SSEEvent] {
        var parser = SSEParser()
        let bytes = Array(text.utf8)
        if !byteAtATime { return parser.feed(bytes) }
        return bytes.flatMap { parser.feed([$0]) }
    }

    @Test func readsTheDashboardsFrames() {
        let wire = "retry: 3000\nevent: ready\ndata: 0\n\n:\n\nevent: changed\ndata: 1\n\n"
        let expected = [SSEEvent(name: "ready", data: "0"), SSEEvent(name: "changed", data: "1")]
        #expect(events(wire) == expected)
        #expect(events(wire, byteAtATime: true) == expected, "split anywhere")
    }

    @Test func heartbeatsAndEmptyEventsSendNothing() {
        #expect(events(":\n\n: keep-alive\n\n").isEmpty)
        #expect(events("event: changed\n\n").isEmpty, "no data, no event")
        #expect(events("event: changed\ndata: 1\n").isEmpty, "not ended yet")
    }

    @Test func anyLineEndingEndsALine() {
        let expected = [SSEEvent(name: "changed", data: "2")]
        #expect(events("event: changed\r\ndata: 2\r\n\r\n") == expected)
        #expect(events("event: changed\rdata: 2\r\r") == expected)
        #expect(events("event: changed\r\ndata: 2\r\n\r\n", byteAtATime: true) == expected)
    }

    @Test func fieldsAreReadAsTheFormatSays() {
        #expect(events("data:a\ndata:  b\n\n") == [SSEEvent(name: "message", data: "a\n b")])
        #expect(events("data\n\n") == [SSEEvent(name: "message", data: "")])
        #expect(events("id: 7\nevent: changed\nunknown: x\ndata: 3\n\n") == [SSEEvent(name: "changed", data: "3")])
        // The event name does not carry over to the next event.
        #expect(events("event: changed\ndata: 1\n\ndata: 2\n\n").last == SSEEvent(name: "message", data: "2"))
    }

    @Test func anOverlongLineIsDropped() {
        let long = "data: " + String(repeating: "x", count: SSEParser.maxLine + 10) + "\n"
        #expect(events(long + "\n").isEmpty)
        #expect(events(long + "\nevent: changed\ndata: 1\n\n") == [SSEEvent(name: "changed", data: "1")])
    }

    @MainActor @Test func thePollSlowsDownOnlyWhileTheSignalIsLive() {
        #expect(FleetLink.live.pollEvery(4, seen: true) == 30)
        #expect(FleetLink.live.pollEvery(60, seen: true) == 60)
        #expect(FleetLink.down(failures: 2).pollEvery(4, seen: true) == 4)
        #expect(FleetLink.unsupported.pollEvery(4, seen: true) == 4)
        #expect(FleetLink.off.pollEvery(4, seen: false) == 15)
    }

    @Test func reconnectsBackOffToThirtySeconds() {
        #expect(FleetLink.reconnectDelay(failures: 0) == 0.5)
        #expect((1...8).map { FleetLink.reconnectDelay(failures: $0) } == [1, 2, 4, 8, 16, 30, 30, 30])
        #expect(FleetLink.reconnectDelay(failures: 1_000) == 30)
    }

    @Test func aStreamClosedAtOnceBacksOffLikeAFailure() {
        #expect(FleetLink.cleanEndFailures(previous: 3, readyFor: .seconds(1800)) == 0, "Tend's lifetime: reconnect soon")
        #expect(FleetLink.cleanEndFailures(previous: 0, readyFor: nil) == 1, "a proxy closing without ready")
        #expect(FleetLink.cleanEndFailures(previous: 2, readyFor: .seconds(30)) == 3, "ready, then closed within a minute")
        #expect(FleetLink.reconnectDelay(failures: FleetLink.cleanEndFailures(previous: 4, readyFor: nil)) > 0.5)
    }

    @Test func afterAFetchThePollerWaitsTheGapThenForAWake() {
        let started = ContinuousClock.now
        #expect(abs(FleetLink.gapLeft(after: started, now: started) - 1.5) < 0.001)
        #expect(abs(FleetLink.gapLeft(after: started, now: started.advanced(by: .seconds(0.4))) - 1.1) < 0.001)
        #expect(FleetLink.gapLeft(after: started, now: started.advanced(by: .seconds(1.5))) == 0, "a slow fetch: next wake at once")
        #expect(FleetLink.gapLeft(after: started, now: started.advanced(by: .seconds(9))) == 0)
    }

    @MainActor @Test func theTimerWakesThePollerOnlyWhenItsIntervalIsUp() {
        let fetched = ContinuousClock.now
        let live = FleetLink.live.pollEvery(4, seen: true)
        let down = FleetLink.down(failures: 1).pollEvery(4, seen: true)
        #expect(FleetLink.pollDue(lastFetch: nil, now: fetched, every: live))
        #expect(!FleetLink.pollDue(lastFetch: fetched, now: fetched.advanced(by: .seconds(10)), every: live), "live: the signal wakes it")
        #expect(FleetLink.pollDue(lastFetch: fetched, now: fetched.advanced(by: .seconds(30)), every: live))
        #expect(FleetLink.pollDue(lastFetch: fetched, now: fetched.advanced(by: .seconds(4)), every: down))
        #expect(!FleetLink.pollDue(lastFetch: fetched, now: fetched.advanced(by: .seconds(3)), every: down))
    }

    @Test func oneOverlongDataLineDropsItsEvent() {
        let long = "data: " + String(repeating: "x", count: SSEParser.maxLine + 10) + "\n"
        #expect(events("event: changed\n" + long + "data: 1\n\n").isEmpty)
        #expect(events(long + "data: 1\n\nevent: changed\ndata: 2\n\n") == [SSEEvent(name: "changed", data: "2")], "the next event is read")
    }

    @Test func nothingGathersWithoutBoundOnTheReceivePath() {
        var reader = SSEReader()
        var most = 0
        var events: [SSEEvent] = []
        func receive(_ text: some Sequence<UInt8>) {
            for byte in text {
                events += reader.receive(byte)
                most = max(most, reader.buffered)
            }
        }
        // A megabyte without a line end, then a good event.
        receive(repeatElement(UInt8(ascii: "x"), count: 1 << 20))
        receive("\n\nevent: changed\ndata: 1\n\n".utf8)
        // Many short data lines in one event: dropped whole.
        receive(Array("data: abcdefgh\n".utf8).repeated(20_000))
        receive("\nevent: changed\ndata: 2\n\n".utf8)
        #expect(events == [SSEEvent(name: "changed", data: "1"), SSEEvent(name: "changed", data: "2")])
        #expect(most <= SSEParser.maxLine + SSEParser.maxEvent + SSEReader.chunkLimit, "held at most \(most) bytes")
    }

    @Test func theReceivePathReadsAnAsyncByteStream() async throws {
        let wire = Array("event: ready\ndata: 0\n\n:\n\n".utf8) + repeatElement(UInt8(ascii: "y"), count: 100_000) + Array("\n\nevent: changed\r\ndata: 1\r\n\r\n".utf8)
        let bytes = AsyncStream<UInt8> { continuation in
            for byte in wire { continuation.yield(byte) }
            continuation.finish()
        }
        let got = Collected()
        try await SSEReader.read(bytes) { got.events.append($0) }
        let events = await MainActor.run { got.events }
        #expect(events == [SSEEvent(name: "ready", data: "0"), SSEEvent(name: "changed", data: "1")])
    }
}

/// How often the chat fetches, and how late a change shows, under the
/// signal streams a busy Fleet makes: the same FleetPacer and gaps the
/// poller uses, run on a virtual clock (fetches take 0.3 s; the poll timer
/// is exact). Each change here is a different helper's state that stays
/// until it is shown (a question waiting, an answer given), so a fetch
/// shows every change before it; one that comes and goes between two
/// fetches is the server's to signal (see the Rust device_events tests).
@Suite struct FleetPacingTests {
    struct Outcome {
        var fetchesPerMinute: Double
        /// Seconds from each real change to the end of the fetch that
        /// shows it; one entry per change.
        var latencies: [Double]
        var p50: Double { latencies.sorted()[latencies.count / 2] }
        var p95: Double { latencies.sorted()[min(latencies.count - 1, latencies.count * 95 / 100)] }
        var worst: Double { latencies.max() ?? .infinity }
    }

    /// The poller's loop: fetch, decide the wait from what it found, wait
    /// it from the fetch's start, then take a wake (a signal kept since the
    /// fetch started, or the poll timer). A fetch finds something when a
    /// change landed since the last one. `live`: the signal is open.
    static func run(signals: [Double], changes: [Double], until end: Double, pollEvery: Double, paced: Bool, fetch: Double = 0.3) -> Outcome {
        let live = !signals.isEmpty
        var pacer = FleetPacer()
        var fetches: [Double] = []
        var next = 0
        var t = 0.0
        var waited = Double.infinity
        var previous = -Double.infinity
        while t < end {
            fetches.append(t)
            let changed = fetches.count == 1 || changes.contains { $0 > previous && $0 <= t }
            previous = t
            let gap = paced ? pacer.gap(waited: waited, changed: changed, live: live) : FleetLink.minGap
            let rested = t + max(gap, fetch)
            while next < signals.count, signals[next] <= t { next += 1 }
            let signal = next < signals.count ? signals[next] : .infinity
            let wake = min(signal, t + pollEvery)
            let at = max(wake, rested)
            waited = at - rested
            t = at
        }
        // Every change is shown by a fetch (the run ends well after the last).
        let latencies = changes.map { change in
            (fetches.first { $0 >= change } ?? .infinity) - change + fetch
        }
        return Outcome(fetchesPerMinute: Double(fetches.count) / (end / 60), latencies: latencies)
    }

    /// Real changes (a question, an answer, a state) about every 12 s,
    /// over the first 560 s of a 600 s run.
    static let changes: [Double] = {
        var seed: UInt64 = 42
        var t = 0.0
        var out: [Double] = []
        while true {
            seed = seed &* 6364136223846793005 &+ 1442695040888963407
            t += 2 + Double(seed >> 33) / Double(1 << 31) * 20
            if t > 560 { return out }
            out.append(t)
        }
    }()

    /// v0.10.81 in a busy Fleet: a coalesced signal every 0.18 s, whatever
    /// changed (activity clocks), real changes among them.
    static let noisy: [Double] = (Array(stride(from: 0.1, to: 600, by: 0.18)) + changes).sorted()
    /// A dashboard signalling noise every 2 s instead.
    static let sparseNoise: [Double] = (Array(stride(from: 0.1, to: 600, by: 2)) + changes).sorted()
    /// The new dashboard: a signal per real change, 50 ms after it.
    static let quiet: [Double] = changes.map { $0 + 0.05 }

    @Test func pacingComparedOnABusyFleet() {
        let end = 600.0
        let live = FleetLink.livePoll
        let rows: [(String, Outcome)] = [
            ("0.7.5 + v0.10.81 (live, noisy)", Self.run(signals: Self.noisy, changes: Self.changes, until: end, pollEvery: live, paced: false)),
            ("new app + v0.10.81 (live, noisy)", Self.run(signals: Self.noisy, changes: Self.changes, until: end, pollEvery: live, paced: true)),
            ("0.7.5 + noise every 2 s", Self.run(signals: Self.sparseNoise, changes: Self.changes, until: end, pollEvery: live, paced: false)),
            ("new app + noise every 2 s", Self.run(signals: Self.sparseNoise, changes: Self.changes, until: end, pollEvery: live, paced: true)),
            ("new app + new server (live)", Self.run(signals: Self.quiet, changes: Self.changes, until: end, pollEvery: live, paced: true)),
            ("0.7.5 + new server (live)", Self.run(signals: Self.quiet, changes: Self.changes, until: end, pollEvery: live, paced: false)),
            ("no fleet_events, 4 s poll", Self.run(signals: [], changes: Self.changes, until: end, pollEvery: 4, paced: true)),
            ("no fleet_events, 2 s poll set", Self.run(signals: [], changes: Self.changes, until: end, pollEvery: 2, paced: true)),
            ("window hidden, 15 s poll", Self.run(signals: [], changes: Self.changes, until: end, pollEvery: 15, paced: true)),
        ]
        for (name, outcome) in rows {
            print(String(format: "PACING %@: %.1f fetches/min, shown after p50 %.2f s, p95 %.2f s, worst %.2f s", name, outcome.fetchesPerMinute, outcome.p50, outcome.p95, outcome.worst))
        }
        let old = rows[0].1, pacedNoisy = rows[1].1, pacedSparse = rows[3].1, quiet = rows[4].1, polling = rows[6].1
        // The model reproduces what jiun-mbp showed: a fetch every 1.5-2 s.
        #expect((30...41).contains(old.fetchesPerMinute))
        // Against today's dashboard: about half the fetches, and a change
        // never later than the longest wait and a fetch.
        #expect(pacedNoisy.fetchesPerMinute <= old.fetchesPerMinute * 0.6)
        #expect(pacedNoisy.worst <= 3.3 + 0.01)
        #expect(pacedSparse.fetchesPerMinute <= old.fetchesPerMinute * 0.6)
        #expect(pacedSparse.worst <= 3.3 + 0.01)
        // With the new dashboard: a fraction of the fetches, shown at once.
        #expect(quiet.fetchesPerMinute < old.fetchesPerMinute / 4)
        #expect(quiet.worst <= FleetLink.minGap + 0.3 + 0.06)
        #expect(rows.allSatisfy { $0.1.latencies.count == Self.changes.count && $0.1.worst.isFinite }, "every change shown")
        // Polling is never paced: the 2 s setting fetches every 2 s.
        #expect(abs(rows[7].1.fetchesPerMinute - 30) < 0.5)
    }

    @Test func realChangesInARowKeepTheShortWait() {
        // 20 s of a real change every 0.5 s: each fetch finds one, so the
        // wait stays 1.5 s; then one alone after a quiet spell.
        let burst = Array(stride(from: 1.0, to: 21, by: 0.5))
        let outcome = Self.run(signals: burst + [40], changes: burst + [40], until: 80, pollEvery: FleetLink.livePoll, paced: true)
        #expect(outcome.worst <= FleetLink.minGap + 0.3 + 0.01)
        #expect(abs(outcome.latencies.last! - 0.3) < 0.01, "after the quiet spell it shows at once")
    }

    @Test func thePacerStretchesOnlyForLiveFetchesThatFindNothing() {
        var pacer = FleetPacer()
        #expect(pacer.gap(waited: 0, changed: false, live: true) == 2.5)
        #expect(pacer.gap(waited: 0.5, changed: false, live: true) == 3)
        #expect(pacer.gap(waited: 0, changed: false, live: true) == 3, "no longer than 3 s")
        #expect(pacer.gap(waited: 0, changed: true, live: true) == 2.5, "found something: one step back, for this wait")
        #expect(pacer.gap(waited: 0, changed: true, live: true) == 1.5)
        _ = pacer.gap(waited: 0, changed: false, live: true)
        #expect(pacer.gap(waited: 28, changed: false, live: true) == 1.5, "after a quiet spell (the 30 s poll): back")
        _ = pacer.gap(waited: 0, changed: false, live: true)
        #expect(pacer.gap(waited: 0, changed: false, live: false) == 1.5, "polling or in the background: never paced")
        for _ in 0..<5 { #expect(pacer.gap(waited: 0.5, changed: false, live: false) == 1.5) }
    }
}

/// A real change shows once, however often the chat fetches the same Fleet.
@MainActor
@Suite struct OnceDeliveredTests {
    /// `asking`: Tend's `awaiting_reply` is set (what makes a question).
    /// `responseAt`: the dashboard's `last_response_at` (older ones send none).
    private func fleet(state: String, response: String? = nil, responseAt: String? = nil, notification: String? = nil, asking: Bool = false, generated: String) throws -> WireFleet {
        var agent: [String: Any] = ["agent_session_id": "a", "kind": "claude_code", "pane": "%1", "state": state, "tmux_session": "w1",
                                    "state_entered_at": "2026-12-14T00:00:00Z", "last_activity_at": generated]
        if let response { agent["last_response"] = response }
        if let responseAt { agent["last_response_at"] = responseAt }
        if let notification { agent["last_notification"] = notification }
        if asking { agent["awaiting_reply"] = ["question": notification ?? "", "since": "2026-12-14T00:00:00Z"] }
        let json: [String: Any] = ["generated_at": generated, "hosts": [["alias": "h", "state": "online", "last_seen_at": generated, "remote": ["agents": [agent]]]]]
        return try JSONDecoder().decode(WireFleet.self, from: JSONSerialization.data(withJSONObject: json))
    }

    private func at(_ second: Int) -> String { String(format: "2026-12-14T00:00:%02dZ", second) }

    private func count(_ store: ChatStore, _ text: String) -> Int {
        store.messages.filter { $0.text == text }.count
    }

    @Test(arguments: ["waiting_input", "waiting_choice"])
    func aQuestionAndAnAnswerShowOnceAcrossRepeatedFetches(waiting: String) throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", generated: at(1)))
        // A question in Tend's real states, fetched again and again
        // (signals, polls, a reconnect) with only clocks moving.
        #expect(store.applyBenchmarkFleet(try fleet(state: waiting, notification: "Should I merge now?", asking: true, generated: at(2))))
        for second in 3...6 {
            #expect(!store.applyBenchmarkFleet(try fleet(state: waiting, notification: "Should I merge now?", asking: true, generated: at(second))), "nothing new")
        }
        #expect(count(store, "Should I merge now?") == 1)
        #expect(store.helpers.first?.state == .needsYou)
        // Then the answer.
        for second in 9...11 {
            store.applyBenchmarkFleet(try fleet(state: "idle", response: "Merged #12.", generated: at(second)))
        }
        #expect(count(store, "Merged #12.") == 1)
        #expect(store.helpers.first?.state != .needsYou)
    }

    @Test func anAnswerWhileStillAskingShowsOnce() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", generated: at(1)))
        store.applyBenchmarkFleet(try fleet(state: "waiting_input", response: "Tests pass.\n\nShip it?", asking: true, generated: at(2)))
        // Still asking: a new response, fetched twice.
        for second in 3...4 {
            store.applyBenchmarkFleet(try fleet(state: "waiting_input", response: "Shipped to staging.\n\nPromote to prod?", asking: true, generated: at(second)))
        }
        #expect(count(store, "Shipped to staging.\n\nPromote to prod?") == 1, "the answer, once")
    }

    @Test func anAnswerCaughtWhileTheNextTurnRunsStillShows() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", generated: at(1)))
        // The turn ended and the next one started between two looks: the
        // answer is final although the helper is working again.
        store.applyBenchmarkFleet(try fleet(state: "working", response: "Step one done.", responseAt: at(2), generated: at(3)))
        #expect(count(store, "Step one done.") == 1)
        // It goes idle with that same answer: not shown again.
        for second in 4...6 {
            store.applyBenchmarkFleet(try fleet(state: "idle", response: "Step one done.", responseAt: at(2), generated: at(second)))
        }
        #expect(count(store, "Step one done.") == 1)
    }

    @Test func theSameWordsFromALaterTurnShowAgain() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", generated: at(1)))
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Done.", responseAt: at(2), generated: at(3)))
        store.applyBenchmarkFleet(try fleet(state: "working", response: "Done.", responseAt: at(2), generated: at(4)))
        // Another turn, the same words.
        for second in 6...8 {
            store.applyBenchmarkFleet(try fleet(state: "idle", response: "Done.", responseAt: at(5), generated: at(second)))
        }
        #expect(count(store, "Done.") == 2)
        // Other words in between, then the first words again.
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Fixed the flake.", responseAt: at(10), generated: at(11)))
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Done.", responseAt: at(12), generated: at(13)))
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Done.", responseAt: at(12), generated: at(14)))
        #expect(count(store, "Done.") == 3)
        #expect(count(store, "Fixed the flake.") == 1)
    }

    @Test func withoutAStampTheSameWordsDoNotRepeat() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", generated: at(1)))
        // An older dashboard: no `last_response_at`, so the text alone counts.
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Done.", generated: at(2)))
        store.applyBenchmarkFleet(try fleet(state: "working", response: "Done.", generated: at(3)))
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Done.", generated: at(4)))
        // The dashboard is updated and starts stamping the answer already shown.
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Done.", responseAt: at(2), generated: at(5)))
        #expect(count(store, "Done.") == 1)
    }

    @Test func anAnswerEndingInAQuestionKeepsBothOnce() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", generated: at(1)))
        // The answer and the question it ends with arrive in one look.
        for second in 2...4 {
            store.applyBenchmarkFleet(try fleet(state: "waiting_input", response: "Tests pass on CI.\n\nShip it?", responseAt: at(2), asking: true, generated: at(second)))
        }
        let answers = store.messages.filter { $0.text == "Tests pass on CI.\n\nShip it?" }
        #expect(answers.count == 1, "the whole answer is in the thread")
        #expect(answers.first?.inMain == false, "the main chat has the question, not the answer twice")
        #expect(store.messages.filter { $0.isQuestion && $0.text == "Ship it?" }.count == 1)
    }

    /// Review P1: an older dashboard (no stamp), looks 3 s apart. The answer
    /// was written and the next turn started between two looks.
    @Test func anAnswerOverTakenByTheNextTurnIsKept() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", response: "Earlier answer.", generated: at(0)))
        // 0.2 s idle/A and 2 s working/A both fall between this look and the last.
        store.applyBenchmarkFleet(try fleet(state: "working", response: "Answer A.", generated: at(3)))
        #expect(count(store, "Answer A.") == 1, "kept although the helper works again")
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Answer A.", generated: at(6)))
        store.applyBenchmarkFleet(try fleet(state: "idle", response: "Answer B.", generated: at(9)))
        #expect(count(store, "Answer A.") == 1)
        #expect(count(store, "Answer B.") == 1)
    }

    @Test func aOneLineQuestionShowsOnce() throws {
        let store = ChatStore(prefs: .ephemeral(), archive: nil)
        store.applyBenchmarkFleet(try fleet(state: "working", generated: at(1)))
        for second in 2...4 {
            store.applyBenchmarkFleet(try fleet(state: "waiting_input", response: "Ship it?", responseAt: at(2), asking: true, generated: at(second)))
        }
        let shown = store.messages.filter { $0.text == "Ship it?" }
        #expect(shown.count == 1, "the answer is the question: shown once")
        #expect(shown.first?.isQuestion == true)
    }

    @Test func aQuestionAndItsAnswerNotifyOnceOthersStillFinish() {
        let now = Date()
        let answerA = ChatMessage(id: "re-a-1", author: .helper("a"), text: "Tests pass.\n\nShip it?", at: now, thread: "a")
        let askA = ChatMessage(id: "ask-a-1", author: .helper("a"), text: "Ship it?", at: now, kind: .question(options: []), thread: "a")
        let answerB = ChatMessage(id: "re-b-1", author: .helper("b"), text: "Done.", at: now, thread: "b")
        let picked = ChatStore.notices([answerA, askA, answerB], needsYou: true, finished: true)
        #expect(picked.map { $0.0.id } == ["ask-a-1", "re-b-1"])
        #expect(picked.map { $0.1 } == [ChatStore.Notice.needsYou, .finished])
        // With "needs you" notifications off, the finished one still tells.
        let quiet = ChatStore.notices([answerA, askA, answerB], needsYou: false, finished: true)
        #expect(quiet.map { $0.0.id } == ["re-a-1", "re-b-1"])
        // Many results condensed into one card still notify each.
        let many = (0..<4).map { ChatMessage(id: "re-h\($0)-x", author: .helper("h\($0)"), text: "done", at: now, thread: "h\($0)") }
        let condensed = ChatStore.condense(many, now: now)
        #expect(condensed.contains { $0.id.hasPrefix("finished-") })
        #expect(ChatStore.notices(condensed, needsYou: true, finished: true).count == 4)
    }

    @Test func aKeptChatFromAnOlderAppDoesNotRepeatItsAnswer() throws {
        // A helper kept by an older app: no `responseStamp` in the archive.
        let current = Helper(host: "h", sessionID: "a", kind: "claude_code", title: "t", state: .finished, lastResponse: "Done.", responseStamp: Date(timeIntervalSince1970: 1), handle: "t")
        var object = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(current)) as? [String: Any])
        #expect(object.removeValue(forKey: "responseStamp") != nil)
        let kept = try JSONDecoder().decode(Helper.self, from: JSONSerialization.data(withJSONObject: object))
        #expect(kept.responseStamp == nil)
        var now = kept
        now.responseStamp = Date()
        #expect(!FleetFeed.isNewAnswer(now, before: kept))
        now.lastResponse = "Done again."
        #expect(FleetFeed.isNewAnswer(now, before: kept))
    }
}


@MainActor private final class Collected: Sendable {
    var events: [SSEEvent] = []
}

private extension Array {
    func repeated(_ times: Int) -> [Element] { Array((0..<times).map { _ in self }.joined()) }
}

@Suite struct FollowupProvenanceTests {
    private func state(_ json: String) throws -> ChatClient.FollowupState {
        try JSONDecoder().decode(ChatClient.FollowupState.self, from: Data(json.utf8))
    }

    @Test func readsProvenanceFromTheFollowupView() throws {
        let verified = try state(#"{"id":"f1","state":"delivered","provenance":"verified"}"#)
        #expect(verified.provenance == "verified" && verified.provenanceReason == nil)
        let refused = try state(#"{"id":"f2","state":"delivered","provenance":"unverified","provenance_reason":"hub_not_trusted"}"#)
        #expect(refused.provenance == "unverified" && refused.provenanceReason == "hub_not_trusted")
        // An older dashboard says nothing about it.
        let old = try state(#"{"id":"f3","state":"accepted","phase":"queued_until_idle"}"#)
        #expect(old.provenance == nil && Provenance(status: old.provenance, reason: old.provenanceReason, host: "mini") == nil)
        #expect(Provenance(status: "someday", reason: nil, host: "mini") == nil, "an unknown status shows nothing")
    }

    /// The label in whatever language the test host runs in.
    private func shown(_ key: String, _ args: CVarArg...) -> String {
        String(format: Bundle.main.localizedString(forKey: key, value: nil, table: nil), arguments: args)
    }

    @Test func labelsSayWhoItCameFrom() {
        let verified = Provenance(status: .verified, host: "jiun-mini")
        #expect(verified.label(hub: "tend.example.dev") == shown("Verified: you, via this device (hub %@)", "tend.example.dev"))
        #expect(verified.label(hub: nil) == shown("Verified as you on %@", "jiun-mini"))
        #expect(verified.hint == nil)
        #expect(Provenance(status: .pending, host: "jiun-mini").label(hub: "h") == shown("Verifying…"))
        let untrusted = Provenance(status: .unverified, reason: "hub_not_trusted", host: "jiun-mini")
        #expect(untrusted.label(hub: "h") == shown("Unverified: %@ doesn't trust this hub yet", "jiun-mini"))
        #expect(untrusted.hint?.contains("tend fleet trust-hub add") == true)
        #expect(Provenance(status: .unverified, reason: "host_unsupported", host: "rtzr").label(hub: "h") == shown("Unverified: %@ needs a newer tend", "rtzr"))
        let generic = shown("Unverified: %@ did not confirm it came from you", "rtzr")
        #expect(Provenance(status: .unverified, reason: "host_did_not_record", host: "rtzr").label(hub: "h") == generic)
        #expect(Provenance(status: .unverified, reason: "something_new", host: "rtzr").label(hub: "h") == generic)
    }

    @Test func labelsHaveKorean() throws {
        let ko = try #require(Bundle.main.path(forResource: "ko", ofType: "lproj").flatMap(Bundle.init(path:)))
        for key in ["Verifying…", "Verified: you, via this device (hub %@)", "Verified as you on %@", "Unverified: %@ doesn't trust this hub yet",
                    "Unverified: %@ needs a newer tend", "Unverified: %@ did not confirm it came from you",
                    "Run `tend fleet trust-hub add` on %@ to trust this hub.", "Update tend on %@."] {
            let value = ko.localizedString(forKey: key, value: "\u{0}missing", table: nil)
            #expect(value != "\u{0}missing" && value != key, "\(key) has Korean")
        }
        #expect(ko.localizedString(forKey: "Unverified: %@ needs a newer tend", value: nil, table: nil).hasPrefix("확인 안 됨"))
    }

    @Test func severalHelpersShowTheOneToLookAt() {
        let ok = Provenance(status: .verified, host: "a")
        let waiting = Provenance(status: .pending, host: "b")
        let not = Provenance(status: .unverified, reason: "host_unsupported", host: "c")
        #expect(Provenance.summary([ok, waiting, not]) == not)
        #expect(Provenance.summary([ok, waiting]) == waiting)
        #expect(Provenance.summary([ok]) == ok)
        #expect(Provenance.summary([]) == nil)
        // A recipient with nothing known (an older dashboard, a failed send)
        // never lets the message read verified; a problem still shows.
        #expect(Provenance.summary([ok, nil]) == nil)
        #expect(Provenance.summary([nil, not]) == not)
        #expect(Provenance.summary([nil, waiting, ok]) == waiting)
    }

    @Test func archivesWithoutProvenanceStillLoad() throws {
        var message = ChatMessage(id: "me-1", author: .me, text: "hi", at: Date(timeIntervalSince1970: 0), recipients: ["h1"])
        message.delivery["h1"] = .delivered
        var object = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(message)) as? [String: Any])
        object.removeValue(forKey: "provenance")
        let old = try JSONDecoder().decode(ChatMessage.self, from: JSONSerialization.data(withJSONObject: object))
        #expect(old.provenance == nil && old.delivery["h1"] == .delivered)
        message.provenance = ["h1": Provenance(status: .unverified, reason: "hub_not_trusted", host: "mini")]
        let back = try JSONDecoder().decode(ChatMessage.self, from: JSONEncoder().encode(message))
        #expect(back.provenance == message.provenance)
    }
}
