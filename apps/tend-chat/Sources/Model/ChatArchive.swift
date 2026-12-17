// Keeps a conversation across launches: the messages, the helpers as last
// seen (so the next look reports only what changed) and, for the demo, the
// pretend fleet itself. One JSON file per place the chat talks to, in the
// app's Application Support folder; nothing leaves the device.
import Foundation

struct ChatArchive: Sendable {
    let folder: URL

    /// The most messages kept; older ones drop off the top.
    static let limit = 400

    static var standard: ChatArchive {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSTemporaryDirectory())
        return ChatArchive(folder: base.appending(path: "dev.tend.chat/Conversations", directoryHint: .isDirectory))
    }

    struct Saved: Codable, Sendable {
        var version = 1
        var savedAt: Date
        var messages: [ChatMessage]
        var helpers: [Helper]
        var computers: [Computer]
        var sentTexts: [String: [String]]
        /// The demo fleet's own state (DemoFleet.archive()).
        var demo: Data?
        /// The app's language when saved.
        var language: String?
        /// Every helper's room, those that left included (see ChatStore.roomOf).
        var rooms: [String: String]?
        /// Per room, the last message read (ChatMessage.seq); nil before 0.7.
        var reads: [String: Int]?
        /// Everything up to this was read when the chat was picked up.
        var readFloor: Int?
        /// The dashboard's chat history cursor these messages reach: kept
        /// in the same file, so the next launch asks for what came after
        /// exactly them (none saved without the messages it covers).
        var chatCursor: String?
        /// How many times the history started over under this chat (a gap,
        /// or a first cursor with messages already here): seq-keyed ids
        /// from a later count are told apart from earlier ones.
        var chatEpoch: Int?
    }

    func load(_ key: String) -> Saved? {
        guard let data = try? Data(contentsOf: file(key)) else { return nil }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return try? decoder.decode(Saved.self, from: data)
    }

    func save(_ saved: Saved, _ key: String) async {
        let file = file(key)
        let folder = folder
        await Task.detached(priority: .utility) {
            let encoder = JSONEncoder()
            encoder.dateEncodingStrategy = .secondsSince1970
            guard let data = try? encoder.encode(saved) else { return }
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            // Not "complete" protection: that refuses the write while the
            // device is locked, which is exactly when the app is sent away
            // and saves. Readable after the first unlock since boot.
            #if os(iOS)
            try? data.write(to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            #else
            try? data.write(to: file, options: [.atomic])
            #endif
        }.value
    }

    func remove(_ key: String) {
        try? FileManager.default.removeItem(at: file(key))
    }

    private func file(_ key: String) -> URL {
        let safe = key.map { $0.isLetter || $0.isNumber || $0 == "-" ? $0 : "_" }
        return folder.appending(path: String(safe) + ".json")
    }
}
