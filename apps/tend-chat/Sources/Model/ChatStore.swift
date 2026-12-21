// The chat's state: computers, helpers, every message, and what sending
// means. One store for the demo fleet and a paired dashboard; only where
// the fleet comes from and where a reply goes differ.
import Foundation
import Observation
import SwiftUI

/// Who a message goes to, worked out from the reply target and @mentions.
enum Addressee: Equatable, Sendable {
    /// No helper named: a new task for Tend to place.
    case tend
    case helpers([String])
    /// @everyone: every helper that can take it.
    case everyone
}

/// An unsent message: its text and attached text files.
struct Draft: Hashable, Sendable {
    var text = ""
    var files: [AttachedFile] = []
    /// In Tend's room: the helper this was a reply to.
    var replyTo: String?
    var isEmpty: Bool { text.isEmpty && files.isEmpty }
}

/// One room's draft, each part observed on its own: typing redraws the
/// field, not the room that only asks who the draft is for.
@MainActor
@Observable
final class DraftEntry {
    var exists = false
    var text = ""
    var files: [AttachedFile] = []
    var replyTo: String?

    var draft: Draft? {
        get { exists ? Draft(text: text, files: files, replyTo: replyTo) : nil }
        set {
            let new = newValue ?? Draft()
            if exists != (newValue != nil) { exists = newValue != nil }
            if text != new.text { text = new.text }
            if files != new.files { files = new.files }
            if replyTo != new.replyTo { replyTo = new.replyTo }
        }
    }
    var hasContent: Bool { exists && !(text.isEmpty && files.isEmpty) }
}

/// Every room's draft, read and written like a dictionary.
@MainActor
struct Drafts {
    fileprivate let book: DraftBook

    subscript(key: String) -> Draft? {
        get { book.entry(key).draft }
        nonmutating set { book.entry(key).draft = newValue }
    }

    subscript(key: String, default value: @autoclosure () -> Draft) -> Draft {
        get { book.entry(key).draft ?? value() }
        nonmutating set { book.entry(key).draft = newValue }
    }

    /// One room's entry, to observe a single part of it.
    func entry(_ key: String) -> DraftEntry { book.entry(key) }

    var isEmpty: Bool { book.entries.values.allSatisfy { !$0.exists } }

    func removeAll() { for entry in book.entries.values { entry.draft = nil } }
}

@MainActor
final class DraftBook {
    fileprivate var entries: [String: DraftEntry] = [:]

    /// Made on first read, so a view that asks before anything is typed
    /// still sees what is typed later.
    func entry(_ key: String) -> DraftEntry {
        if let entry = entries[key] { return entry }
        let entry = DraftEntry()
        entries[key] = entry
        return entry
    }
}

/// A small text file attached to a message; it goes out inline, in a
/// fenced block, since helpers take text.
struct AttachedFile: Hashable, Identifiable, Sendable {
    var id = UUID()
    var name: String
    var text: String

    /// Per file; the whole message must also fit `ChatStore.payloadLimit`.
    static let limit = 7_000

    /// The message with its files after it.
    static func compose(_ text: String, files: [AttachedFile]) -> String {
        guard !files.isEmpty else { return text }
        let blocks = files.map { "\($0.name):\n```\n\($0.text)\n```" }
        return ([text].filter { !$0.isEmpty } + blocks).joined(separator: "\n\n")
    }
}

/// Views that read one helper observe that helper's changes.
@MainActor
@Observable
private final class HelperEntry {
    var value: Helper

    init(_ value: Helper) { self.value = value }
}

/// Who is in one room: views that show a room observe it alone, not the
/// whole fleet (and each member through its HelperEntry).
@MainActor
@Observable
private final class RoomEntry {
    var members: [String]

    init(_ members: [String]) { self.members = members }
}

@MainActor
@Observable
final class ChatStore {
    enum Source: Equatable {
        case demo
        case dashboard(Pairing)
    }

    private(set) var source: Source = .demo
    /// What Settings changed; the chat reads it as it goes.
    let prefs: Preferences
    /// Every computer, hidden ones too (Settings lists them all).
    private(set) var allComputers: [Computer] = []
    /// Every helper as the fleet reported it, before Settings styled it.
    private var rawHelpers: [Helper] = [] {
        didSet {
            styledHelpers = nil; newsCache = nil
            let live = Set(rawHelpers.map(\.roomID))
            if live != liveRooms { liveRooms = live }
            for helper in rawHelpers { formerHandles[helper.id] = helper.handle }
        }
    }
    /// Sessions with a helper in them (hidden computers' too).
    private var liveRooms: Set<String> = []
    /// Handles of helpers seen in this run, to name a room after they left.
    @ObservationIgnored private var formerHandles: [String: String] = [:]
    private(set) var messages: [ChatMessage] = [] {
        didSet {
            if !stamping { stampRooms(from: oldValue.count) }
            messageIDs = Set(messages.map(\.id))
            mainMessageCache = nil
            threads = nil
            roomMessages = [:]
            newsCache = nil
            scheduleSave()
            if !stamping { refreshList() }
        }
    }
    @ObservationIgnored private var stamping = false

    /// New messages for one helper get its room as it is now, for good.
    private func stampRooms(from start: Int) {
        var stamped = messages
        var changed = false
        for index in stamped.indices where stamped[index].seq == nil {
            lastSeq += 1
            stamped[index].seq = lastSeq
            changed = true
        }
        if start < stamped.count {
            for index in start..<stamped.count where stamped[index].room == nil {
                let helperID = stamped[index].thread ?? (stamped[index].recipients.count == 1 ? stamped[index].recipients[0] : nil)
                if let helperID, let helper = byID[helperID] {
                    stamped[index].room = helper.roomID
                    changed = true
                }
            }
        }
        guard changed else { return }
        stamping = true
        messages = stamped
        stamping = false
    }
    private var mainFilter: MainMessageFilter {
        MainMessageFilter(hiddenComputers: prefs.hiddenComputers, styles: prefs.styles, news: prefs.news)
    }
    /// The newest arrival's ChatMessage.seq.
    @ObservationIgnored private var lastSeq = 0
    @ObservationIgnored private var newsCache: [String: RoomNews]?
    @ObservationIgnored private var messageIDs: Set<String> = []
    @ObservationIgnored private var threads: [String: [ChatMessage]]?
    /// Each room's messages as last worked out: a room redrawn with nothing
    /// new gets the same array (cheap to compare), not a fresh filter.
    @ObservationIgnored private var roomMessages: [String: [ChatMessage]] = [:]
    @ObservationIgnored private var mainMessageCache: (filter: MainMessageFilter, messages: [ChatMessage])?
    @ObservationIgnored private var styledHelpers: (settings: HelperStyling, helpers: [Helper])?

    private struct MainMessageFilter: Equatable {
        let hiddenComputers: Set<String>
        let styles: [String: HelperStyle]
        let news: NewsLevel
    }

    private struct HelperStyling: Equatable {
        let avatars: AvatarStyle
        let styles: [String: HelperStyle]
    }

    /// A helper to open, asked for from outside the chat (a notification).
    var openRequest: String?

    /// The room asked for, once: the first window to take it opens it.
    func takeOpenRequest() -> String? {
        defer { openRequest = nil }
        return openRequest
    }
    /// Latest look at a helper's screen, per helper.
    private(set) var screens: [String: [Attachment]] = [:]
    /// The helper the main composer replies to. Kept in Tend's own draft,
    /// so only that draft being sent, or cancelled, lets it go: answering a
    /// card or moving between rooms (in any window) leaves it as it is.
    var replyTarget: String? {
        get { let entry = drafts.entry(Self.tendDraft); return entry.exists ? entry.replyTo : nil }
        set { drafts[Self.tendDraft, default: Draft()].replyTo = newValue }
    }
    static let tendDraft = "tend"
    /// What was typed (and attached) in each room's field and not sent:
    /// kept when you move to another room and back.
    var drafts: Drafts { Drafts(book: draftBook) }
    @ObservationIgnored private let draftBook = DraftBook()
    /// The person is typing in the main composer: Tend looks down at it.
    var composing = false
    /// One line about something that went wrong, shown over the composer.
    var problem: String?
    /// The dashboard allows replies to a helper (`followup` feature).
    private(set) var canReply = true
    private(set) var loaded = false

    private var demo: DemoFleet?
    private var client: ChatClient?
    /// The connection's one fetching loop; it fetches when woken.
    private var poller: Task<Void, Never>?
    /// Wakes the poller: the live signal, the poll timer, coming to the
    /// front. Keeps the newest wake, so one during a fetch is not lost.
    @ObservationIgnored private var wake: AsyncStream<Void>.Continuation?
    /// Wakes the poller when its poll interval is up.
    @ObservationIgnored private var ticker: Task<Void, Never>?
    /// Reads GET /api/device/events and wakes the poller on a signal.
    @ObservationIgnored private var stream: Task<Void, Never>?
    /// How the live signal stands (written by the stream task).
    @ObservationIgnored private(set) var link: FleetLink = .off {
        didSet { if oldValue == .live, link != .live { linkDrops &+= 1 } }
    }
    /// How many times the live signal has stopped, so a wait sees a drop
    /// even when the link is back before it looks.
    @ObservationIgnored private var linkDrops = 0
    /// `linkDrops` as the pacer last saw it.
    @ObservationIgnored private var pacedDrops = 0
    /// The dashboard lists `fleet_events`; nil until features are read.
    @ObservationIgnored private var hasFleetEvents: Bool?
    /// When the last fetch started (written by the poller).
    @ObservationIgnored private var lastFetch: ContinuousClock.Instant?
    /// Fetches of the fleet that failed in a row with a passing fault
    /// (`FleetLink.retriesSoon`): while the signal is live the poll comes
    /// back soon after one (`FleetLink.pollEvery`).
    @ObservationIgnored private var fetchFailures = 0
    /// When the stream now open said `ready` (it reached Tend, not a
    /// proxy); nil before.
    @ObservationIgnored private var streamReadyAt: ContinuousClock.Instant?
    /// The live signal's failures in a row and its next try, kept for the
    /// connection: a window hidden and seen again (or the app sent to the
    /// background and back) does not start the backoff over.
    @ObservationIgnored private var streamFailures = 0
    @ObservationIgnored private var streamRetryAt: ContinuousClock.Instant?
    /// Counts fleet signals, so a waiting follow-up looks again soon.
    @ObservationIgnored private var signals = 0
    /// Moves on with every connect and stop: a task holding another value
    /// writes nothing.
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var byID: [String: Helper] = [:] {
        didSet {
            roomMessages = [:]
            updateHelperEntries()
        }
    }
    private var helperEntries: [String: HelperEntry] = [:]
    /// Set only when a room comes or goes; a room's members change inside
    /// its entry.
    private var roomEntries: [String: RoomEntry] = [:]

    private func updateRoomEntries() {
        var byRoom: [String: [String]] = [:]
        for helper in byID.values { byRoom[helper.roomID, default: []].append(helper.id) }
        for key in byRoom.keys { byRoom[key]?.sort() }
        if byRoom.count != roomEntries.count || byRoom.keys.contains(where: { roomEntries[$0] == nil }) {
            roomEntries = Dictionary(uniqueKeysWithValues: byRoom.map { id, members in
                (id, roomEntries[id] ?? RoomEntry(members))
            })
        }
        for (id, members) in byRoom {
            if let entry = roomEntries[id], entry.members != members { entry.members = members }
        }
    }

    private func updateHelperEntries() {
        defer { updateRoomEntries() }
        if byID.count != helperEntries.count || byID.keys.contains(where: { helperEntries[$0] == nil }) {
            helperEntries = Dictionary(uniqueKeysWithValues: byID.map { id, helper in
                (id, helperEntries[id] ?? HelperEntry(helper))
            })
        }
        for (id, helper) in byID {
            if let entry = helperEntries[id], entry.value != helper {
                entry.value = helper
            }
        }
    }

    /// What this chat sent each helper, as the helper got it.
    private var sentTexts: [String: Set<String>] = [:]
    /// Tend is "typing" (the first messages arrive one by one).
    private(set) var tendTyping = false
    /// Bumps when the person sends something: Tend hops.
    private(set) var sendPulse = 0
    /// Bumps when a helper's message arrives.
    private(set) var arrivalPulse = 0
    /// Per helper: bumps when a message from the main chat reaches its
    /// room (its face hops in the header).
    private(set) var receivedPulse: [String: Int] = [:]
    /// The rooms (tmux sessions), left to right, in the order they first
    /// showed up: a room does not move while you look at it.
    private(set) var roomOrder: [String] = []

    /// Each helper's room, kept after it leaves: a room's conversation
    /// stays whole while the session lives on with others in it.
    private(set) var roomOf: [String: String] = [:] {
        didSet { roomMessages = [:] }
    }

    /// The rooms the chat shows (sessions not on a hidden computer).
    var rooms: [String] {
        let entries = roomEntries
        let hidden = prefs.hiddenComputers
        return roomOrder.filter { entries[$0] != nil && !hidden.contains(Self.host(ofRoom: $0)) }
    }

    /// The list's sections and order, kept and replaced only when they
    /// change: the list then is not redrawn for news that moves nothing
    /// (each row follows its own room).
    struct RoomListModel: Equatable {
        /// Tend, the rooms that need you, then the others, latest news first.
        var order: [String] = ["tend"]
        var waiting: Set<String> = []
        /// Rooms whose name is used on another computer too.
        var namedTwice: Set<String> = []
    }
    private(set) var listModel = RoomListModel()
    private struct ListShape: Equatable {
        let id: String, room: String, needsYou: Bool, session: String?, handle: String, pane: String?
    }
    @ObservationIgnored private var listShape: [ListShape] = []

    /// Works the list out again (after the fleet, the messages or the
    /// settings change).
    func refreshList() {
        let crews = crews
        let order = RoomList.order(store: self, crews: crews)
        let names = RoomList.namesUsedTwice(crews)
        let model = RoomListModel(
            order: order,
            waiting: Set(crews.values.filter { $0.waiting > 0 }.map(\.id)),
            namedTwice: Set(crews.values.filter { names.contains($0.name) }.map(\.id))
        )
        if model != listModel { listModel = model }
    }

    /// Every room shown, by id.
    var crews: [String: Crew] { Crew.group(helpers, letters: prefs.avatars == .letters) }

    func crew(_ id: String) -> Crew? {
        guard id != ChatHome.tend, let ids = roomEntries[id]?.members else { return nil }
        let members = ids.compactMap { helper($0) }
        guard let first = members.first, !prefs.hiddenComputers.contains(first.host) else { return nil }
        return Crew.group(members, letters: prefs.avatars == .letters)[id]
    }

    /// The room a helper is in.
    func crew(of helperID: String) -> Crew? { helper(helperID).flatMap { crew($0.roomID) } }

    /// Everything between you and the helpers of one room: what was said
    /// in it (its room fixed then), and older lines by who it was with,
    /// helpers that have left included.
    func messages(in crew: Crew) -> [ChatMessage] { messages(inRoom: crew.id) }

    func messages(inRoom id: String) -> [ChatMessage] {
        #if os(macOS)
        ChatPerformanceBench.count("roomMessages.read")
        #endif
        // Read either way, so a view showing the room follows both.
        let messages = messages
        _ = roomOf
        if let cached = roomMessages[id] { return cached }
        #if os(macOS)
        ChatPerformanceBench.count("roomMessages.filter")
        #endif
        let found = messages.filter { message in
            if let room = room(of: message) { return room == id }
            return message.recipients.contains { home($0) == id }
        }
        roomMessages[id] = found
        return found
    }

    /// Sessions whose helpers have all left, with what was said there:
    /// they stay open to read (latest first), not to write in.
    var endedRooms: [String] {
        let news = news
        let hidden = prefs.hiddenComputers
        return news.keys
            .filter { $0 != ChatHome.tend && !liveRooms.contains($0) && !hidden.contains(Self.host(ofRoom: $0)) }
            .sorted { (news[$0]?.last?.at ?? .distantPast) > (news[$1]?.last?.at ?? .distantPast) }
    }

    /// An ended room's name: its tmux session, or the helper it was.
    func endedName(_ room: String) -> String {
        if let hash = room.firstIndex(of: "#") { return String(room[room.index(after: hash)...]) }
        return formerHandles[room].map { "@\($0)" } ?? String(localized: "Ended session")
    }

    static func host(ofRoom room: String) -> String {
        String(room.prefix { $0 != "#" && $0 != "/" })
    }

    /// The room a helper was last in, even after it left.
    func lastRoom(of helper: String) -> String? { home(helper) }

    /// The room a line belongs to: fixed when it was said, or (for older
    /// lines) where its one helper was first seen. Nil for a line to
    /// several helpers without a fixed room: it shows in each of theirs.
    func room(of message: ChatMessage) -> String? {
        if let room = message.room { return room }
        let helper = message.thread ?? (message.recipients.count == 1 ? message.recipients[0] : nil)
        return helper.flatMap(home)
    }

    private func home(_ helper: String) -> String? { roomOf[helper] ?? byID[helper]?.roomID }

    // MARK: Read and unread

    /// Per room (Tend's too), the newest message read there.
    private(set) var readMarks: [String: Int] = [:] {
        didSet { newsCache = nil; scheduleSave() }
    }
    /// Everything up to this counts as read (the chat as kept before 0.7).
    private(set) var readFloor = 0 {
        didSet { newsCache = nil }
    }

    /// What is new in a room, for the list and Tend's session news.
    struct RoomNews: Equatable {
        /// The newest line said in the room, by anyone.
        var last: ChatMessage?
        /// The newest from its helpers (or Tend about them).
        var latest: ChatMessage?
        /// Messages from them since you last looked (small notes not counted).
        var unread = 0
        /// The first of those.
        var firstUnread: String?
    }

    /// Every room's news (Tend's room under ChatHome.tend), worked out once
    /// per change.
    var news: [String: RoomNews] {
        // Read what it depends on even when cached, so every view that
        // asks is refreshed when any of it changes.
        // (Not the helpers: a message's room comes from roomOf, which
        // every helper is in once seen.)
        _ = messages; _ = readMarks; _ = readFloor; _ = roomOf
        let filter = mainFilter
        if let newsCache, newsFilter == filter { return newsCache }
        let main = Set(mainMessages.map(\.id))
        let tendMark = readMarks[ChatHome.tend] ?? 0
        var out: [String: RoomNews] = [:]
        for message in messages where message.kind != .divider {
            var rooms: [String] = []
            if let room = room(of: message) {
                rooms.append(room)
            } else {
                rooms += Set(message.recipients.compactMap(home))
            }
            let inMain = main.contains(message.id)
            // A question shows in its room and in Tend's: read in either
            // is read in both.
            let seenIn = rooms.map { readMarks[$0] ?? 0 }.max() ?? 0
            if inMain { rooms.append(ChatHome.tend) }
            for room in rooms {
                var entry = out[room, default: RoomNews()]
                entry.last = message
                if message.author != .me {
                    entry.latest = message
                    let read = max(readFloor, readMarks[room] ?? 0, inMain ? max(tendMark, seenIn) : 0)
                    if message.kind != .note, (message.seq ?? 0) > read {
                        entry.unread += 1
                        if entry.firstUnread == nil { entry.firstUnread = message.id }
                    }
                }
                out[room] = entry
            }
        }
        newsCache = out
        newsFilter = filter
        return out
    }
    @ObservationIgnored private var newsFilter: MainMessageFilter?

    /// You have seen everything in this room so far.
    func markRead(_ room: String) { markRead(room, through: lastSeq) }

    /// You have seen this room up to the message numbered `seq` (the
    /// last one that reached the screen); later arrivals stay unread.
    func markRead(_ room: String, through seq: Int) {
        guard (news[room]?.unread ?? 0) > 0, seq > (readMarks[room] ?? 0) else { return }
        readMarks[room] = min(seq, lastSeq)
    }

    /// Who a message typed in this room goes to: the helper picked (kept
    /// in the room's draft, fixed when you start writing), else the room's
    /// lead. A draft whose helper has left goes nowhere until you pick
    /// again: it was written for that one.
    func target(in crew: Crew) -> Helper? {
        // Who it is for first; whether anything is written only matters
        // once that helper has left.
        let draft = drafts.entry(crew.id)
        if draft.exists, let picked = draft.replyTo {
            if let helper = crew.members.first(where: { $0.id == picked }) { return helper }
            if draft.hasContent { return nil }
        }
        return crew.lead
    }

    /// The draft in this room was written for a helper that has left.
    func targetLeft(in crew: Crew) -> Bool {
        let draft = drafts.entry(crew.id)
        guard draft.exists, let picked = draft.replyTo, !crew.members.contains(where: { $0.id == picked }) else { return false }
        return draft.hasContent
    }

    func pick(_ helperID: String, in crewID: String) {
        drafts[crewID, default: Draft()].replyTo = helperID
    }
    private var arrivals: Task<Void, Never>?
    /// Messages `arrivals` has yet to let in, in order: saved with the
    /// others (and let in at once when news comes on top), so a cursor
    /// saved past them never loses them.
    @ObservationIgnored private var pendingArrivals: [ChatMessage] = []
    /// The dashboard's chat history cursor the messages reach; nil before
    /// the first answer that had one (or from a dashboard without it).
    @ObservationIgnored private(set) var chatCursor: String? {
        didSet { if chatCursor != oldValue { scheduleSave() } }
    }
    /// Asks a dashboard for a first cursor (and no history).
    static let chatStart = "start"
    /// Moves on each time the history starts over with messages already
    /// here (a gap, a first cursor): the dashboard's seq may start over
    /// too, so ids keyed by it get this count (ChatArchive.Saved.chatEpoch).
    @ObservationIgnored private(set) var chatEpoch = 0

    /// Where the conversation is kept between launches; nil keeps nothing
    /// (tests, snapshots).
    @ObservationIgnored private let archive: ChatArchive?
    @ObservationIgnored private var saver: Task<Void, Never>?
    /// The chat was picked up from the archive: the next look at the fleet
    /// reports what changed while the app was closed.
    @ObservationIgnored private var resumed = false

    init(prefs: Preferences = Preferences(), archive: ChatArchive? = .standard) {
        self.prefs = prefs
        self.archive = archive
    }

    /// The language the app speaks now ("ko", "en").
    static var language: String { Bundle.main.preferredLocalizations.first ?? "en" }

    private var archiveKey: String {
        switch source {
        case .demo: "demo"
        case .dashboard(let pairing): "dashboard-\(pairing.origin.host() ?? "unknown")"
        }
    }

    // MARK: Keeping the conversation

    private func scheduleSave() {
        guard archive != nil, loaded else { return }
        saver?.cancel()
        saver = Task { [weak self] in
            try? await Task.sleep(for: .seconds(1.2))
            guard !Task.isCancelled else { return }
            await self?.saveNow()
        }
    }

    func saveNow() async {
        guard let archive, loaded else { return }
        let saved = ChatArchive.Saved(
            savedAt: Date(),
            // Those still arriving too: the cursor below already covers them.
            messages: Array((messages + pendingArrivals.filter { !messageIDs.contains($0.id) }).suffix(ChatArchive.limit)),
            helpers: rawHelpers,
            computers: allComputers,
            sentTexts: sentTexts.mapValues { Array($0) },
            demo: demo?.archive(),
            language: Self.language,
            rooms: roomOf,
            reads: readMarks,
            readFloor: readFloor,
            chatCursor: chatCursor,
            chatEpoch: chatEpoch
        )
        await archive.save(saved, archiveKey)
    }

    /// Picks up the saved conversation for the current source, if any.
    private func restore() -> Bool {
        guard let saved = archive?.load(archiveKey), !saved.messages.isEmpty else { return false }
        // The demo's helpers speak the language they were made in: after a
        // language change, start a fresh demo in the new one.
        if source == .demo, saved.language != Self.language { return false }
        lastSeq = saved.messages.compactMap(\.seq).max() ?? 0
        messages = saved.messages
        if let reads = saved.reads {
            readMarks = reads
            readFloor = saved.readFloor ?? 0
        } else {
            // Kept before there were read marks: all of it was seen.
            readFloor = lastSeq
        }
        rawHelpers = saved.helpers
        byID = Dictionary(saved.helpers.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        allComputers = saved.computers
        sentTexts = saved.sentTexts.mapValues { Set($0) }
        roomOf = saved.rooms ?? [:]
        for helper in saved.helpers where roomOf[helper.id] == nil { roomOf[helper.id] = helper.roomID }
        orderRooms()
        // Deliveries still in flight when the app closed will never settle.
        for index in messages.indices where messages[index].author == .me {
            for (helper, delivery) in messages[index].delivery where delivery == .sending {
                messages[index].delivery[helper] = .failed(String(localized: "the app closed before it went out"))
            }
        }
        if source == .demo, let fleet = DemoFleet(restoring: saved.demo) { demo = fleet }
        resumeWaitingFollowups()
        chatCursor = saved.chatCursor
        chatEpoch = saved.chatEpoch ?? 0
        resumed = true
        loaded = true
        refreshList()
        return true
    }

    /// The computers the chat shows (not hidden in Settings).
    var computers: [Computer] { allComputers.filter { !prefs.hiddenComputers.contains($0.alias) } }

    /// Every helper with its nickname and look from Settings.
    var allHelpers: [Helper] {
        #if os(macOS)
        ChatPerformanceBench.count("allHelpers.read")
        let began = ChatPerformanceBench.measuring ? ContinuousClock.now : nil
        defer { if let began { ChatPerformanceBench.measure("allHelpers", since: began) } }
        #endif
        // Read observable dependencies on hits too, so settings and fleet
        // changes still refresh callers.
        let raw = rawHelpers
        let settings = HelperStyling(avatars: prefs.avatars, styles: prefs.styles)
        if let styledHelpers, styledHelpers.settings == settings { return styledHelpers.helpers }
        let helpers = raw.map { styled($0, avatars: settings.avatars, style: settings.styles[$0.id] ?? HelperStyle()) }
        styledHelpers = (settings, helpers)
        return helpers
    }

    /// The helpers the chat shows: not on a hidden computer.
    var helpers: [Helper] { allHelpers.filter { !prefs.hiddenComputers.contains($0.host) } }

    private func styled(_ raw: Helper, avatars: AvatarStyle, style: HelperStyle) -> Helper {
        var helper = raw
        if let nickname = style.nickname { helper.handle = nickname }
        var look = BlobLook.seeded(raw.id, letter: BlobLook.initial(of: helper.handle))
        if avatars == .letters { look.shape = .letter }
        if let hue = style.hue { look.hue = hue }
        if let shape = style.shape { look.shape = shape }
        helper.styledLook = look
        return helper
    }

    /// Helpers working on something you sent them and not yet answered:
    /// they show a typing bubble.
    var pendingReplies: [Helper] {
        helpers.filter { helper in
            guard helper.state == .working else { return false }
            let mine = messages.lastIndex { $0.author == .me && $0.recipients.contains(helper.id) && $0.delivery[helper.id] == .delivered }
            let theirs = messages.lastIndex { $0.author == .helper(helper.id) && $0.kind != .note }
            guard let mine else { return false }
            return theirs.map { $0 < mine } ?? true
        }
    }

    /// The main chat: what is marked for it, minus hidden computers, quiet
    /// helpers and (with less news) helper notes that live in threads.
    var mainMessages: [ChatMessage] {
        #if os(macOS)
        ChatPerformanceBench.count("mainMessages.read")
        let began = ChatPerformanceBench.measuring ? ContinuousClock.now : nil
        defer { if let began { ChatPerformanceBench.measure("mainMessages", since: began) } }
        #endif
        let messages = messages
        let filter = mainFilter
        if let mainMessageCache, mainMessageCache.filter == filter { return mainMessageCache.messages }
        // Tend's room is the conversation with Tend: what you said, Tend's
        // answers, and helpers' questions. Their results and small news stay
        // in their rooms; the room list and the session news card point there.
        let main = messages.filter { message in
            guard message.inMain else { return false }
            if case .helper = message.author, !message.isQuestion { return false }
            if message.isFinishedRoster { return false }
            guard let thread = message.thread else { return true }
            if !filter.hiddenComputers.isEmpty, let host = thread.split(separator: "/").first,
               filter.hiddenComputers.contains(String(host)) { return false }
            guard message.author != .me else { return true }
            if filter.styles[thread]?.muted == true { return false }
            if filter.news == .important, message.kind == .note { return false }
            return true
        }
        mainMessageCache = (filter, main)
        return main
    }

    func thread(_ helperID: String) -> [ChatMessage] {
        #if os(macOS)
        ChatPerformanceBench.count("thread.read")
        let began = ChatPerformanceBench.measuring ? ContinuousClock.now : nil
        defer { if let began { ChatPerformanceBench.measure("thread", since: began) } }
        #endif
        let messages = messages
        if let threads { return threads[helperID] ?? [] }
        var threads: [String: [ChatMessage]] = [:]
        for message in messages {
            if let thread = message.thread { threads[thread, default: []].append(message) }
            for recipient in Set(message.recipients) where recipient != message.thread {
                threads[recipient, default: []].append(message)
            }
        }
        self.threads = threads
        return threads[helperID] ?? []
    }

    func helper(_ id: String) -> Helper? {
        guard let helper = helperEntries[id]?.value else { return nil }
        return styled(helper, avatars: prefs.avatars, style: prefs.style(id))
    }

    func helper(handle: String) -> Helper? {
        helpers.first { $0.handle.caseInsensitiveCompare(handle) == .orderedSame }
    }

    var isDemo: Bool { source == .demo }

    // MARK: Source

    /// `intro`: Tend says hello and the first messages arrive one by one,
    /// as in the app; off for tests and snapshots that need them at once.
    /// `fresh`: forget the saved demo conversation and start over.
    func startDemo(intro: Bool = false, fresh: Bool = false) {
        stop()
        source = .demo
        demo = DemoFleet()
        client = nil
        canReply = true
        reset()
        if fresh { archive?.remove(archiveKey) }
        if !fresh, restore(), let demo {
            apply(demo.snapshot(), first: false, stagger: true, resumedNow: true)
            return
        }
        apply(demo!.snapshot(), first: true, stagger: intro, intro: intro)
    }

    func connect(_ pairing: Pairing) {
        stop()
        source = .dashboard(pairing)
        demo = nil
        client = ChatClient(origin: pairing.origin, token: pairing.token)
        reset()
        _ = restore()
        generation += 1
        let mine = generation
        let (wakes, wake) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
        self.wake = wake
        poller = Task { [weak self] in await self?.run(connection: mine, wakes: wakes) }
        ticker = Task { [weak self] in await self?.tick(connection: mine, wake: wake) }
    }

    func signOut() {
        if let client { Task { try? await client.forget() } }
        archive?.remove(archiveKey)
        Pairing.clear()
        startDemo()
    }

    func stop() {
        generation += 1
        poller?.cancel()
        poller = nil
        ticker?.cancel()
        ticker = nil
        stream?.cancel()
        stream = nil
        wake?.finish()
        wake = nil
        hasFleetEvents = nil
        link = .off
        lastFetch = nil
        fetchFailures = 0
        streamFailures = 0
        streamRetryAt = nil
    }

    // MARK: Fetching (one loop per connection)

    /// This connection's task, not cancelled: it may write.
    private func owns(_ connection: Int) -> Bool {
        !Task.isCancelled && generation == connection
    }

    /// Fetch at once, then whenever woken; after each fetch wait at least
    /// the pacer's gap from its start (1.5 s, longer while wakes never stop).
    /// A wake during the fetch or the wait is kept, so a change after a
    /// fetch is always fetched.
    private func run(connection mine: Int, wakes: AsyncStream<Void>) async {
        var pacer = FleetPacer()
        await fetchOnce(connection: mine, pacer: &pacer, waited: .infinity)
        var rested = ContinuousClock.now
        for await _ in wakes {
            guard owns(mine) else { return }
            await fetchOnce(connection: mine, pacer: &pacer, waited: FleetLink.seconds(ContinuousClock.now - rested))
            rested = ContinuousClock.now
        }
    }

    /// `waited`: how long after the last wait the wake came.
    private func fetchOnce(connection mine: Int, pacer: inout FleetPacer, waited: Double) async {
        // A cancelled loop from an earlier connection must not fetch for
        // this one (it may first run after this one's features arrived).
        guard owns(mine) else { return }
        if hasFleetEvents == nil {
            await loadFeatures(connection: mine)
            guard owns(mine) else { return }
            startStream(connection: mine)
        }
        let started = ContinuousClock.now
        lastFetch = started
        let changed = await poll(first: !loaded)
        guard owns(mine) else { return }
        // Decided now, from what this fetch found. A stream that dropped
        // since the last decision (even if back) starts the pacing over.
        let steady = linkDrops == pacedDrops
        pacedDrops = linkDrops
        let minimum = pacer.gap(waited: waited, changed: changed, live: link == .live && steady)
        // A longer wait ends at the usual 1.5 s once the signal has stopped
        // being live (dropped, or the app went to the background), even if
        // it is back before the wait looks; and the pacing starts over.
        let drops = pacedDrops
        var dropped = false
        while owns(mine) {
            if link != .live || linkDrops != drops {
                dropped = true
                pacer = FleetPacer()
            }
            let now = ContinuousClock.now
            let left = FleetLink.gapLeft(after: started, now: now, gap: dropped ? FleetLink.minGap : minimum)
            if left <= 0 { return }
            try? await Task.sleep(for: .seconds(min(left, 0.25)))
        }
    }

    /// Wakes the poller when no fetch has started for its poll interval:
    /// 30 s while the live signal is, else as set. Checks each second, so
    /// coming back on screen polls soon.
    private func tick(connection mine: Int, wake: AsyncStream<Void>.Continuation) async {
        while owns(mine) {
            try? await Task.sleep(for: .seconds(1))
            guard owns(mine) else { return }
            #if os(macOS)
            // No window to see: the live signal closes (polls come slowly)
            // and opens again, with a look at once, when one is seen.
            let visible = seen
            if onScreen != visible { onScreen = visible }
            #endif
            let every = link.pollEvery(prefs.pollSeconds, seen: seen, failedFetches: fetchFailures)
            if FleetLink.pollDue(lastFetch: lastFetch, now: ContinuousClock.now, every: every) { wake.yield() }
        }
    }

    // MARK: Live fleet signal

    /// Opens the live signal if the dashboard has it and the app is in
    /// front (iOS closes it in the background).
    private func startStream(connection mine: Int) {
        guard stream == nil, onScreen, hasFleetEvents == true, link != .unsupported,
              let client, let wake, generation == mine else { return }
        stream = Task { [weak self] in await self?.watch(connection: mine, client: client, wake: wake) }
    }

    private func watch(connection mine: Int, client: ChatClient, wake: AsyncStream<Void>.Continuation) async {
        while owns(mine) {
            // A try still due from before (this task may be new after the
            // window or app came back): wait for it.
            if let due = streamRetryAt, due > ContinuousClock.now {
                try? await Task.sleep(until: due, clock: .continuous)
                guard owns(mine) else { return }
            }
            streamRetryAt = nil
            streamReadyAt = nil
            do {
                try await client.watchFleet { [weak self] event in
                    guard let self, self.owns(mine) else { return }
                    switch event.name {
                    case "ready": self.streamReadyAt = ContinuousClock.now
                    case "changed": self.signals += 1
                    default: return
                    }
                    self.link = .live
                    wake.yield()
                }
                guard owns(mine) else { return }
                // Tend ended a stream it had opened, a while after `ready`
                // (its lifetime): open a new one soon. Any other clean end
                // (a proxy closing at once) backs off like a failure.
                streamFailures = FleetLink.cleanEndFailures(previous: streamFailures, readyFor: streamReadyAt.map { ContinuousClock.now - $0 })
                link = .down(failures: streamFailures)
            } catch {
                guard owns(mine) else { return }
                switch error {
                case ChatClient.StreamEnd.unsupported:
                    link = .unsupported
                    return
                case ChatError.signedOut, ChatError.notAllowed:
                    link = .off
                    return
                default:
                    // A stream that was live counts as the first failure.
                    streamFailures = link == .live ? 1 : streamFailures + 1
                    link = .down(failures: streamFailures)
                }
            }
            let delay = FleetLink.reconnectDelay(failures: streamFailures) * Double.random(in: 0.8...1.2)
            streamRetryAt = ContinuousClock.now.advanced(by: .seconds(delay))
        }
    }

    /// Up to `seconds`, or until a fleet signal (but at least one second),
    /// so a queued follow-up shows delivered soon after it is.
    private func waitForChange(upTo seconds: Double) async throws {
        let start = signals
        var waited = 0.0
        while waited < seconds {
            try await Task.sleep(for: .milliseconds(250))
            waited += 0.25
            if waited >= 1, signals != start { return }
        }
    }

    private func reset() {
        arrivals?.cancel()
        arrivals = nil
        pendingArrivals = []
        chatCursor = nil
        chatEpoch = 0
        tendTyping = false
        allComputers = []
        rawHelpers = []
        roomOrder = []
        listShape = []
        roomOf = [:]
        receivedPulse = [:]
        byID = [:]
        messages = []
        lastSeq = 0
        readMarks = [:]
        readFloor = 0
        screens = [:]
        sentTexts = [:]
        // Unsent text and files belong to the place they were written for.
        drafts.removeAll()
        problem = nil
        loaded = false
        resumed = false
    }

    private func loadFeatures(connection mine: Int) async {
        guard let client else { return }
        let features = try? await client.features()
        guard owns(mine), let features else { return }
        canReply = features.contains("followup")
        hasFleetEvents = features.contains("fleet_events")
    }

    /// Whether the fetch changed anything shown (a failed one counts as a
    /// change: nothing to slow down for).
    @discardableResult
    private func poll(first: Bool) async -> Bool {
        guard let client else { return true }
        let asked = generation
        var changed = true
        let since = chatCursor ?? Self.chatStart
        do {
            let fleet = try await client.fleet(chatSince: since)
            // Another dashboard, the demo or signed out meanwhile; or the
            // cursor moved under this fetch (its history is not after it).
            guard asked == generation, since == chatCursor ?? Self.chatStart else { return true }
            changed = receive(fleet, asked: since, first: first)
            if problem != nil, problem == lastPollProblem { problem = nil }
            lastPollProblem = nil
            fetchFailures = 0
        } catch is CancellationError {
        } catch where asked != generation {
        } catch ChatError.signedOut {
            problem = ChatError.signedOut.errorDescription
            stop()
        } catch {
            // Only a passing fault is tried again sooner; any other keeps
            // the usual poll (and ends a run of passing ones).
            fetchFailures = FleetLink.retriesSoon(error) ? fetchFailures + 1 : 0
            lastPollProblem = error.localizedDescription
            problem = lastPollProblem
        }
        return changed
    }

    /// How often to look, in seconds: as set while a window shows, no
    /// more than every 15 s while none does.
    nonisolated static func pollEvery(_ seconds: Double, seen: Bool) -> Double {
        seen ? seconds : max(seconds, 15)
    }

    /// Takes one answer of GET /api/device/fleet asked with `chat_since =
    /// since` (nil: asked without it): the history in it first, then the
    /// snapshot against where that history left each helper; the cursor
    /// moves only once all of it is in the chat (or queued to arrive).
    /// A dashboard without the history (no `chat_cursor`) works as before.
    @discardableResult
    func receive(_ fleet: WireFleet, asked since: String?, first: Bool = false) -> Bool {
        let replays = since != nil && since != Self.chatStart && fleet.chatCursor != nil
        let gap = replays && fleet.chatGap == true
        // A new baseline under messages already here: its seq may start
        // over, so what it numbers is told apart from what came before.
        let startsOver = gap || (since == Self.chatStart && fleet.chatCursor != nil && loaded)
        if startsOver { chatEpoch += 1 }
        let history = ChatHistory(events: replays ? fleet.chatEvents ?? [] : [], gap: gap, epoch: chatEpoch)
        let changed: Bool
        if resumed {
            changed = apply(fleet, first: false, stagger: true, resumedNow: true, history: history)
        } else {
            changed = apply(fleet, first: first || !loaded, stagger: !loaded, history: history)
        }
        chatCursor = fleet.chatCursor
        return changed
    }

    /// The chat history one fleet answer brought.
    struct ChatHistory {
        var events: [WireChatEvent] = []
        /// Some of it is gone: say so, the snapshot has only the latest.
        var gap = false
        /// ChatStore.chatEpoch the events belong to.
        var epoch = 0
    }

    /// `id` for a message replayed from the history: one keyed by the
    /// event's seq ("…-s12") gets the epoch from the first restart on, so
    /// seq 12 after a restart is not taken for seq 12 before it. Ids keyed
    /// by text and stamp stay as they are: a kept message is not repeated.
    nonisolated static func epochID(_ id: String, seqs: Set<UInt64>, epoch: Int) -> String {
        guard epoch > 0, let mark = id.range(of: "-s", options: .backwards),
              let seq = UInt64(id[mark.upperBound...]), seqs.contains(seq) else { return id }
        return "\(id)-e\(epoch)"
    }

    #if os(macOS)
    @discardableResult
    func applyBenchmarkFleet(_ fleet: WireFleet) -> Bool {
        apply(fleet, first: false)
    }
    #endif

    private var lastPollProblem: String?
    /// iOS: the app is in front. Polls come every pollSeconds while the
    /// app is seen, otherwise every 15 s at most; the live signal is open
    /// only while it is.
    @ObservationIgnored var onScreen = true {
        didSet {
            guard onScreen != oldValue, client != nil else { return }
            if onScreen {
                startStream(connection: generation)
                // Back in front: look now rather than at the next poll.
                wake?.yield()
            } else {
                stream?.cancel()
                stream = nil
                link = link.leavingScreen
            }
        }
    }

    /// Looked at by the poller itself, each second: it outlives windows.
    /// Set by `--bench-live`: a window counts as seen without one on screen.
    static var benchSeen: Bool?
    private var seen: Bool {
        #if os(macOS)
        if let benchSeen = Self.benchSeen { return benchSeen }
        return NSApplication.shared.windows.contains { $0.isVisible && $0.occlusionState.contains(.visible) }
        #else
        onScreen
        #endif
    }

    /// `resumedNow`: the first look after picking the chat up from the
    /// archive; what changed meanwhile goes under a "New" line.
    /// Whether anything shown changed (helpers or computers): the pacer
    /// waits longer only after fetches that found nothing.
    @discardableResult
    private func apply(_ fleet: WireFleet, first: Bool, stagger: Bool = false, intro: Bool = false, resumedNow: Bool = false, history: ChatHistory = ChatHistory()) -> Bool {
        let now = Date()
        let newComputers = FleetFeed.computers(fleet)
        // The history first: each answer and question since the last look,
        // and the helpers as it left them (those gone since included), so
        // the snapshot adds only what came after it.
        var baseline = byID
        var replayed: [ChatMessage] = []
        if !first, !history.events.isEmpty {
            var seqs = Set<UInt64>()
            let events = history.events.sorted { $0.seq < $1.seq }.filter { seqs.insert($0.seq).inserted }
            let result = FleetFeed.replay(events, previous: byID, now: now)
            baseline.merge(result.helpers) { $1 }
            // Each helper's room as the history last saw it: one that came
            // and went between two looks (stopped ones are not in the
            // baseline) still has a room for its lines.
            var eventRooms: [String: String] = [:]
            for event in events where !event.agent.sessionID.isEmpty {
                let id = "\(event.host)/\(event.agent.sessionID)"
                eventRooms[id] = event.agent.tmuxSession.map { "\(event.host)#\($0)" } ?? id
            }
            for (id, room) in eventRooms where roomOf[id] == nil { roomOf[id] = room }
            for helper in result.helpers.values where formerHandles[helper.id] == nil {
                formerHandles[helper.id] = helper.handle
            }
            replayed = result.messages.map { message in
                var message = Self.renamed(message, Self.epochID(message.id, seqs: seqs, epoch: history.epoch))
                let helperID = message.thread ?? (message.recipients.count == 1 ? message.recipients[0] : nil)
                if message.room == nil, let helperID, let room = eventRooms[helperID] ?? baseline[helperID]?.roomID { message.room = room }
                return message
            }
        }
        let newHelpers = FleetFeed.helpers(fleet, previous: baseline, now: now)
        let helpersChanged = newHelpers != rawHelpers
        let changed = first || helpersChanged || newComputers != allComputers || !replayed.isEmpty || history.gap
        var incoming = first || helpersChanged || baseline != byID
            ? FleetFeed.messages(old: baseline, new: newHelpers, computers: newComputers, first: first, now: now)
            : []
        incoming = replayed + incoming
        if history.gap {
            // Visible, so a missing answer is not mistaken for none.
            incoming.insert(ChatMessage(id: "gap-\(now.timeIntervalSince1970)", author: .tend, text: String(localized: "Some helper news may be missing."), at: now), at: 0)
        }
        // Only touch what changed: every view reading helpers redraws otherwise.
        if newComputers != allComputers { allComputers = newComputers }
        if helpersChanged {
            rawHelpers = newHelpers
            byID = Dictionary(newHelpers.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            // The first room each was seen in: where its older lines belong.
            for helper in newHelpers where roomOf[helper.id] == nil { roomOf[helper.id] = helper.roomID }
            orderRooms()
            // The list moves only with who is in which room, who needs
            // you and names: not with every summary or timestamp.
            let shape = newHelpers.map { ListShape(id: $0.id, room: $0.roomID, needsYou: $0.state == .needsYou, session: $0.session, handle: $0.handle, pane: $0.pane) }
            if shape != listShape {
                listShape = shape
                refreshList()
            }
        }
        resumed = false
        var fresh: [ChatMessage] = []
        // Not again what is in, still arriving, or earlier in this batch.
        var known = messageIDs.union(pendingArrivals.map(\.id))
        for message in incoming where known.insert(message.id).inserted {
            if message.id.hasPrefix("prompt-"), let helperID = message.thread, sentByMe(helperID, prompt: byID[helperID]?.lastPrompt) {
                continue
            }
            fresh.append(message)
        }
        fresh = Self.condense(fresh, now: now)
        // Only when something will show under it in Tend's room.
        if resumedNow, fresh.contains(where: { $0.inMain && !($0.author != .me && $0.author != .tend && !$0.isQuestion) }) {
            fresh.insert(ChatMessage(id: "new-\(now.timeIntervalSince1970)", line: .whileAway, at: now, kind: .divider), at: 0)
        }
        if fresh.isEmpty {
            if isDemo { settleDeliveries() }
            if !loaded { loaded = true }
            return changed
        }
        if stagger {
            arrive(one: fresh, intro: intro ? Self.intro(now) : [])
        } else {
            // Not ahead of an earlier batch still arriving.
            if !pendingArrivals.isEmpty { flushArrivals() }
            messages.append(contentsOf: fresh)
            notify(fresh)
            if fresh.contains(where: { if case .helper = $0.author { true } else { false } }) { arrivalPulse += 1 }
        }
        if isDemo { settleDeliveries() }
        if !loaded { loaded = true }
        return changed
    }

    /// The same message under another id (ChatMessage.id is fixed).
    private static func renamed(_ message: ChatMessage, _ id: String) -> ChatMessage {
        guard id != message.id else { return message }
        return ChatMessage(id: id, author: message.author, text: message.text, at: message.at, kind: message.kind, attachments: message.attachments,
                           thread: message.thread, recipients: message.recipients, replyTo: message.replyTo, inMain: message.inMain,
                           delivery: message.delivery, answered: message.answered, line: message.line, settled: message.settled,
                           payload: message.payload, followupKeys: message.followupKeys, room: message.room, seq: message.seq)
    }

    /// New sessions' rooms go on the right; rooms whose helpers all left go.
    private func orderRooms() {
        let live = Set(rawHelpers.map(\.roomID))
        var order = roomOrder.filter { live.contains($0) }
        var known = Set(order)
        // Newest last; on the first look, the ones needing you first.
        let rank: [HelperState: Int] = [.needsYou: 0, .working: 1, .finished: 2, .idle: 3, .offline: 4]
        let first = order.isEmpty
        let fresh = (first ? rawHelpers.sorted { (rank[$0.state] ?? 9) < (rank[$1.state] ?? 9) } : rawHelpers)
        for helper in fresh where !known.contains(helper.roomID) {
            known.insert(helper.roomID)
            order.append(helper.roomID)
        }
        if order != roomOrder { roomOrder = order }
    }

    /// Many results at once read as a wall: past two, finished helpers are
    /// gathered into one card from Tend (each result stays in its thread).
    /// Questions always come one by one.
    static func condense(_ fresh: [ChatMessage], now: Date) -> [ChatMessage] {
        let results = fresh.filter { message in
            guard message.inMain, case .helper = message.author, message.id.hasPrefix("re-") else { return false }
            return true
        }
        guard results.count > 2 else { return fresh }
        var out = fresh.map { message in
            var message = message
            if results.contains(where: { $0.id == message.id }) { message.inMain = false }
            return message
        }
        let ids = results.compactMap(\.thread)
        out.append(ChatMessage(
            id: "finished-\(ids.joined().stableHash)",
            author: .tend,
            line: .finishedCount(ids.count),
            at: now,
            kind: .roster(helperIDs: ids)
        ))
        return out
    }

    /// Tells the person, when Tend Chat is in the background, that a helper
    /// asks something or finished (Settings → Notifications).
    private func notify(_ fresh: [ChatMessage]) {
        let shown = Self.current(fresh, helpers: byID).filter { message in
            guard case .helper(let id) = message.author, let helper = helper(id) else { return false }
            return !prefs.hiddenComputers.contains(helper.host)
        }
        for (message, notice) in Self.notices(shown, needsYou: prefs.notifyNeedsYou, finished: prefs.notifyFinished) {
            guard case .helper(let id) = message.author, let helper = helper(id) else { continue }
            switch notice {
            case .needsYou:
                Notifier.post(id: message.id, helperID: id, title: String(localized: "@\(helper.handle) needs you"), body: message.text)
            case .finished:
                Notifier.post(id: message.id, helperID: id, title: String(localized: "@\(helper.handle) finished"), body: message.text)
            }
        }
    }

    enum Notice: Equatable { case needsYou, finished }

    /// What of a batch is still news now (replayed history brings earlier
    /// turns too): per helper, a question only while it still asks exactly
    /// that, and only its newest answer. The rest goes in the chat quietly.
    nonisolated static func current(_ fresh: [ChatMessage], helpers: [String: Helper]) -> [ChatMessage] {
        var lastAsk: [String: String] = [:]
        var lastAnswer: [String: String] = [:]
        for message in fresh {
            guard case .helper(let id) = message.author else { continue }
            if message.isQuestion { lastAsk[id] = message.id }
            if message.id.hasPrefix("re-") { lastAnswer[id] = message.id }
        }
        return fresh.filter { message in
            guard case .helper(let id) = message.author else { return true }
            if message.isQuestion {
                guard lastAsk[id] == message.id, let helper = helpers[id], helper.state == .needsYou else { return false }
                return message.text == (helper.question ?? TendLine.needYou.text)
            }
            if message.id.hasPrefix("re-") { return lastAnswer[id] == message.id }
            return true
        }
    }

    /// Which fresh messages are worth a notification. A helper whose answer
    /// ends in a question it asks in the same look gets the "needs you"
    /// alone, not a "finished" for the same turn as well; other helpers'
    /// answers in that look still tell they finished.
    nonisolated static func notices(_ fresh: [ChatMessage], needsYou: Bool, finished: Bool) -> [(ChatMessage, Notice)] {
        let asking: Set<String> = needsYou ? Set(fresh.compactMap { message in
            guard case .helper(let id) = message.author, case .question = message.kind else { return nil }
            return id
        }) : []
        return fresh.compactMap { message in
            guard case .helper(let id) = message.author else { return nil }
            if case .question = message.kind { return needsYou ? (message, .needsYou) : nil }
            if message.id.hasPrefix("re-"), finished, !asking.contains(id) { return (message, .finished) }
            return nil
        }
    }

    /// Lets messages in one at a time with Tend "typing" in between, so a
    /// full screen of news reads like a conversation, not a dump. Messages
    /// only in a thread go in at once.
    private func arrive(one fresh: [ChatMessage], intro: [ChatMessage]) {
        // What an earlier batch has yet to let in goes in now, ahead.
        flushArrivals()
        let quiet = fresh.filter { !$0.inMain }
        messages.append(contentsOf: quiet)
        pendingArrivals = intro + fresh.filter(\.inMain)
        arrivals = Task { [weak self] in
            var index = 0
            while let message = self?.pendingArrivals.first {
                guard !Task.isCancelled else { return }
                let isTend = message.author == .tend && message.kind != .divider
                if isTend { self?.tendTyping = true }
                try? await Task.sleep(for: .milliseconds(isTend ? 600 : (index < 6 ? 280 : 100)))
                guard let self, !Task.isCancelled, self.pendingArrivals.first?.id == message.id else { return }
                self.tendTyping = false
                self.pendingArrivals.removeFirst()
                if !self.messageIDs.contains(message.id) { self.messages.append(message) }
                self.arrivalPulse += 1
                index += 1
            }
        }
    }

    /// Lets in at once whatever is still arriving.
    private func flushArrivals() {
        arrivals?.cancel()
        arrivals = nil
        tendTyping = false
        let rest = pendingArrivals.filter { !messageIDs.contains($0.id) }
        pendingArrivals = []
        if !rest.isEmpty { messages.append(contentsOf: rest) }
    }

    static func intro(_ now: Date) -> [ChatMessage] {
        (0..<3).map { ChatMessage(id: "intro-\($0)", line: .intro($0), at: now, kind: .text) }
    }

    /// The helper's new prompt is what this chat sent it: no need to say so.
    private func sentByMe(_ helperID: String, prompt: String?) -> Bool {
        guard let prompt else { return false }
        return sentTexts[helperID]?.contains(prompt) ?? false
    }

    /// A message queued for a helper counts as delivered once it is working.
    private func settleDeliveries() {
        for index in messages.indices where messages[index].author == .me {
            for (helperID, delivery) in messages[index].delivery where delivery == .queued {
                if byID[helperID]?.state == .working, isDemo { messages[index].delivery[helperID] = .delivered }
            }
        }
    }

    // MARK: Sending

    /// Who `text` goes to: the reply target, else the @mentioned helpers,
    /// else Tend.
    func addressee(of text: String, replyingTo target: String?) -> Addressee {
        if let target { return .helpers([target]) }
        var named: [String] = []
        for match in text.matches(of: /@([\p{L}\p{N}][\p{L}\p{N}-]*)/) {
            let handle = String(match.1)
            if ["everyone", "all", "모두"].contains(handle.lowercased()) { return .everyone }
            if let helper = helper(handle: handle), !named.contains(helper.id) { named.append(helper.id) }
        }
        return named.isEmpty ? .tend : .helpers(named)
    }

    /// Sends from the main chat (`thread` nil) or from a helper's thread.
    /// The most a message (with its files) may be: the dashboard takes
    /// follow-ups and new tasks up to 8 KiB.
    static let payloadLimit = 8_000

    static func fits(_ text: String, files: [AttachedFile]) -> Bool {
        AttachedFile.compose(text.trimmingCharacters(in: .whitespacesAndNewlines), files: files).utf8.count <= payloadLimit
    }

    /// Sends what was typed. Who it goes to is read from the typed text
    /// alone: an attached file that happens to say "@everyone" changes
    /// nothing. Files are added after the address is taken off.
    func send(_ raw: String, thread: String? = nil, files: [AttachedFile] = []) {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty || !files.isEmpty else { return }
        let replyTo = thread == nil ? lastMessage(from: replyTarget) : lastMessage(from: thread)
        let addressee = addressee(of: text, replyingTo: thread ?? replyTarget)
        if thread == nil { replyTarget = nil }
        sendPulse += 1
        let now = Date()
        switch addressee {
        case .tend:
            let request = AttachedFile.compose(text, files: files)
            messages.append(ChatMessage(id: "me-\(UUID().uuidString)", author: .me, text: request, at: now))
            if files.isEmpty, Self.asksForStatus(text) {
                answerStatus(now)
                return
            }
            let choices = computers.filter(\.online).map(\.alias)
            if choices.isEmpty {
                messages.append(ChatMessage(id: "tend-\(now.timeIntervalSince1970)", line: .noComputers, at: now))
            } else {
                let id = "where-\(UUID().uuidString)"
                messages.append(ChatMessage(id: id, line: .whereToRun, at: now, kind: .chooseWhere(request: request, computers: choices)))
                // Settings → New tasks go to: picked for the person, shown as picked.
                if let preferred = prefs.defaultComputer, choices.contains(preferred) { choose(preferred, for: id) }
            }
        case .helpers(let ids):
            deliver(text, files: files, to: ids, replyTo: replyTo, fromThread: thread)
        case .everyone:
            // Not to one that is asking something: it would read a bulk
            // instruction as its answer.
            let ids = helpers.filter { $0.reachable && $0.state != .working && $0.state != .needsYou }.map(\.id)
            if ids.isEmpty {
                messages.append(ChatMessage(id: "tend-\(now.timeIntervalSince1970)", line: .everyoneBusy, at: now))
            } else {
                deliver(text, files: files, to: ids, replyTo: nil, fromThread: nil)
            }
        }
    }

    /// "What's everyone doing?", "status", "다들 뭐해?": answered by Tend
    /// from what it already knows, not handed out as a task.
    static func asksForStatus(_ text: String) -> Bool {
        let lower = text.lowercased()
        let phrases = ["what's everyone", "whats everyone", "what is everyone", "status", "who's working", "who is working", "how's it going", "anyone need", "뭐해", "뭐 해", "현황", "상태", "어떻게 돼", "진행 상황"]
        return lower.count < 60 && phrases.contains { lower.contains($0) }
    }

    /// "What's everyone doing?" from the + menu: always Tend's answer,
    /// whoever the field was about to reply to.
    func askStatus() {
        let now = Date()
        sendPulse += 1
        messages.append(ChatMessage(id: "me-\(UUID().uuidString)", author: .me, text: String(localized: "What's everyone doing?"), at: now))
        answerStatus(now)
    }

    private func answerStatus(_ now: Date) {
        let rank: [HelperState: Int] = [.needsYou: 0, .working: 1, .finished: 2, .idle: 3, .offline: 4]
        let ordered = helpers.sorted { (rank[$0.state] ?? 9) < (rank[$1.state] ?? 9) }
        let waiting = helpers.filter { $0.state == .needsYou }.count
        let working = helpers.filter { $0.state == .working }.count
        let line: TendLine = helpers.isEmpty ? .nobodyWorking : .status(working: working, waiting: waiting)
        Task { @MainActor in
            self.tendTyping = true
            try? await Task.sleep(for: .milliseconds(700))
            self.tendTyping = false
            self.messages.append(ChatMessage(id: "status-\(UUID().uuidString)", line: line, at: now, kind: .roster(helperIDs: ordered.map(\.id))))
        }
    }

    private func lastMessage(from helperID: String?) -> String? {
        guard let helperID else { return nil }
        return messages.last { $0.author == .helper(helperID) }?.id
    }

    private func deliver(_ text: String, files: [AttachedFile] = [], to ids: [String], replyTo: String?, fromThread: String?) {
        let now = Date()
        let id = "me-\(UUID().uuidString)"
        let stripped = text.isEmpty ? "" : Self.stripAddress(text, handles: ids.compactMap { byID[$0]?.handle })
        let sent = AttachedFile.compose(stripped, files: files)
        var message = ChatMessage(id: id, author: .me, text: AttachedFile.compose(text, files: files), at: now, thread: ids.count == 1 ? ids[0] : nil, recipients: ids, replyTo: replyTo, inMain: fromThread == nil)
        message.payload = sent
        for helperID in ids {
            // One that left meanwhile can't get it: say so instead of
            // leaving it "sending" forever.
            guard byID[helperID] != nil else {
                message.delivery[helperID] = .failed(String(localized: "this helper has left"))
                continue
            }
            message.delivery[helperID] = .sending
            sentTexts[helperID, default: []].insert(sent)
        }
        messages.append(message)
        for helperID in ids {
            guard let helper = byID[helperID] else { continue }
            Task { await self.followup(sent, to: helper, messageID: id) }
        }
        if fromThread == nil { settleLater(id, recipients: ids) }
    }

    /// A moment after a message to helpers leaves the main chat, its bubble
    /// moves on to their rooms; a receipt stays, and each face hops.
    private func settleLater(_ messageID: String, recipients: [String]) {
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(1100))
            guard let index = self.messages.firstIndex(where: { $0.id == messageID }) else { return }
            withAnimation(.spring(response: 0.55, dampingFraction: 0.8)) {
                self.messages[index].settled = true
                for helper in recipients { self.receivedPulse[helper, default: 0] += 1 }
            }
        }
    }

    /// The text as the helper gets it: without the @handles that only told
    /// Tend where it goes.
    static func stripAddress(_ text: String, handles: [String]) -> String {
        var words = text.split(separator: " ", omittingEmptySubsequences: false).map(String.init)
        let drop = Set((handles + ["everyone", "all", "모두"]).map { "@" + $0.lowercased() })
        words.removeAll { word in
            let bare = word.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: ",.:;!?"))
            return drop.contains(bare)
        }
        let result = words.joined(separator: " ").trimmingCharacters(in: .whitespacesAndNewlines)
        return result.isEmpty ? text : result
    }

    private func setDelivery(_ messageID: String, _ helperID: String, _ delivery: Delivery) {
        guard let index = messages.firstIndex(where: { $0.id == messageID }) else { return }
        messages[index].delivery[helperID] = delivery
    }

    private func followup(_ text: String, to helper: Helper, messageID: String) async {
        if let demo {
            try? await Task.sleep(for: .milliseconds(450))
            if demo.isWorking(helper.sessionID) {
                setDelivery(messageID, helper.id, .queued)
                try? await Task.sleep(for: .seconds(3))
            }
            demo.receive(helper.sessionID, text: text)
            setDelivery(messageID, helper.id, .delivered)
            apply(demo.snapshot(), first: false)
            try? await Task.sleep(for: .seconds(2.5))
            demo.finish(helper.sessionID, reply: demo.reply(to: text, helper: helper))
            apply(demo.snapshot(), first: false)
            return
        }
        guard let client else { return }
        guard canReply else {
            setDelivery(messageID, helper.id, .failed(String(localized: "replies are off on this dashboard (allow_session_followup)")))
            return
        }
        // One key per message and helper, kept until the dashboard says it
        // failed: Try Again after a lost answer or a failed poll asks about
        // the same follow-up instead of sending it twice.
        let key = followupKey(messageID, helper.id)
        do {
            var state = try await client.followup(host: helper.host, sessionID: helper.sessionID, text: text, key: key)
            // Tracked while the dashboard keeps it (until expires_at), the
            // answer after the last wait included.
            let started = Date()
            var deadline = started.addingTimeInterval(300)
            while true {
                if let expires = state.expiresAt { deadline = max(deadline, expires.addingTimeInterval(30)) }
                switch state.state {
                case "delivered":
                    setDelivery(messageID, helper.id, .delivered)
                    return
                case "failed":
                    // Settled: a new try is a new follow-up.
                    forgetFollowupKey(messageID, helper.id)
                    setDelivery(messageID, helper.id, .failed(state.reason ?? "failed"))
                    return
                case "unknown":
                    setDelivery(messageID, helper.id, .failed(String(localized: "the computer could not confirm it; look at the helper")))
                    return
                default:
                    if state.phase == "waiting_on_conflict" {
                        // The dashboard offers it again by itself until it
                        // expires; never sent again from here.
                        setDelivery(messageID, helper.id, .waitingOnConflict(retryAt: state.conflict?.nextRetryAt))
                    } else {
                        setDelivery(messageID, helper.id, .queued)
                    }
                }
                guard let id = state.id, Date() < deadline else { return }
                try await waitForChange(upTo: state.phase == "waiting_on_conflict" || Date().timeIntervalSince(started) > 300 ? 30 : 5)
                state = try await client.followupState(id: id)
            }
        } catch is CancellationError {
        } catch {
            setDelivery(messageID, helper.id, .failed(error.localizedDescription))
        }
    }

    /// Follow-ups still waiting when the app closed keep waiting on the
    /// dashboard: ask again with the same key (the dashboard answers with
    /// that follow-up as it is now; nothing is sent twice) and track it.
    private func resumeWaitingFollowups() {
        guard demo == nil else { return }
        // Only while the dashboard surely still has it (it keeps one at
        // most 6 hours before it settles, and a settled one for days): an
        // older key could otherwise send it again.
        let since = Date().addingTimeInterval(-6 * 3600)
        for message in messages where message.author == .me && message.at > since {
            for (helperID, delivery) in message.delivery {
                let waiting: Bool
                switch delivery {
                case .queued, .waitingOnConflict: waiting = true
                default: waiting = false
                }
                guard waiting, message.followupKeys?[helperID] != nil, let payload = message.payload, let helper = byID[helperID] else { continue }
                Task { await self.followup(payload, to: helper, messageID: message.id) }
            }
        }
    }

    private func followupKey(_ messageID: String, _ helperID: String) -> String {
        guard let index = messages.firstIndex(where: { $0.id == messageID }) else { return UUID().uuidString }
        if let key = messages[index].followupKeys?[helperID] { return key }
        let key = UUID().uuidString
        messages[index].followupKeys = (messages[index].followupKeys ?? [:]).merging([helperID: key]) { _, new in new }
        return key
    }

    private func forgetFollowupKey(_ messageID: String, _ helperID: String) {
        guard let index = messages.firstIndex(where: { $0.id == messageID }) else { return }
        messages[index].followupKeys?[helperID] = nil
    }

    /// The person picked a computer for a new task.
    func choose(_ computer: String, for messageID: String) {
        guard let index = messages.firstIndex(where: { $0.id == messageID }),
              case .chooseWhere(let request, _) = messages[index].kind, messages[index].answered == nil else { return }
        messages[index].answered = computer
        let now = Date()
        if let demo {
            askProject(request: request, computer: computer, projects: demo.projects(on: computer), now: now)
            return
        }
        guard let client else { return }
        Task {
            do {
                let options = try await client.workOptions(host: computer)
                guard options.allowed else { throw ChatError.off(String(localized: "Starting work is off on this dashboard (allow_work_start).")) }
                guard !options.projects.isEmpty else { throw ChatError.off(String(localized: "\(computer) has no approved project folder.")) }
                self.askProject(request: request, computer: computer, projects: options.projects, now: now)
            } catch {
                self.messages.append(ChatMessage(id: "fail-\(now.timeIntervalSince1970)", line: .couldNotStart(computer: computer, reason: error.localizedDescription), at: Date()))
            }
        }
    }

    /// One project: start there. Several: Tend asks which.
    private func askProject(request: String, computer: String, projects: [String], now: Date) {
        if projects.count == 1 {
            start(request: request, computer: computer, project: projects[0])
            return
        }
        messages.append(ChatMessage(
            id: "project-\(UUID().uuidString)", line: .whichProject(computer: computer), at: now,
            kind: .chooseProject(request: request, computer: computer, projects: projects)
        ))
    }

    /// The person picked a project for a new task.
    func chooseProject(_ project: String, for messageID: String) {
        guard let index = messages.firstIndex(where: { $0.id == messageID }),
              case .chooseProject(let request, let computer, _) = messages[index].kind, messages[index].answered == nil else { return }
        messages[index].answered = project
        start(request: request, computer: computer, project: project)
    }

    private func start(request: String, computer: String, project: String) {
        let now = Date()
        if let demo {
            let session = demo.start(on: computer, project: project, request: request)
            apply(demo.snapshot(), first: false)
            Task {
                try? await Task.sleep(for: .seconds(4))
                demo.finish(session, reply: String(localized: "Finished: \(request.firstLine ?? request). Preview: https://github.com/Open330/tend/pull/\(Int.random(in: 850...899))"))
                self.apply(demo.snapshot(), first: false)
            }
            return
        }
        guard let client else { return }
        Task {
            do {
                let options = try await client.workOptions(host: computer)
                let work = try await client.startWork(host: computer, project: project, pipeline: options.pipelines.first ?? "solo", request: request, key: UUID().uuidString)
                self.messages.append(ChatMessage(id: "started-\(now.timeIntervalSince1970)", line: .started(work: work, computer: computer, project: project), at: Date()))
            } catch {
                self.messages.append(ChatMessage(id: "fail-\(now.timeIntervalSince1970)", line: .couldNotStart(computer: computer, reason: error.localizedDescription), at: Date()))
            }
        }
    }

    /// Sends a message again to the helpers it did not reach.
    func retry(_ messageID: String) {
        guard let index = messages.firstIndex(where: { $0.id == messageID }) else { return }
        let message = messages[index]
        let failed = message.delivery.compactMap { id, delivery -> String? in
            if case .failed = delivery { return id } else { return nil }
        }
        let sent = message.payload ?? Self.stripAddress(message.text, handles: message.recipients.compactMap { helper($0)?.handle })
        for helperID in failed {
            guard let helper = byID[helperID] else {
                messages[index].delivery[helperID] = .failed(String(localized: "this helper has left"))
                continue
            }
            messages[index].delivery[helperID] = .sending
            sendPulse += 1
            Task { await self.followup(sent, to: helper, messageID: messageID) }
        }
    }

    /// An option on a helper's question card.
    func answer(_ option: String, to messageID: String) {
        guard let index = messages.firstIndex(where: { $0.id == messageID }), case .helper(let helperID) = messages[index].author else { return }
        messages[index].answered = option
        send(option, thread: helperID)
    }

    // MARK: Looking

    /// Takes a fresh look at what the helper's screens show.
    func look(at helperID: String) async {
        guard let helper = byID[helperID] else { return }
        var found: [Attachment] = []
        if let demo {
            try? await Task.sleep(for: .milliseconds(300))
            found.append(Attachment(.terminal(helperID: helperID, text: demo.capture(helper), at: Date())))
            if let browser = demo.browser(helper) {
                found.append(Attachment(.browser(helperID: helperID, page: browser.url, title: browser.title, at: Date())))
            }
        } else if let client {
            do {
                let text = try await client.capture(host: helper.host, sessionID: helper.sessionID)
                found.append(Attachment(.terminal(helperID: helperID, text: text, at: Date())))
            } catch {
                problem = error.localizedDescription
            }
        }
        screens[helperID] = found
    }
}
