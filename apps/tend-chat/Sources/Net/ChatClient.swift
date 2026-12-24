// The dashboard routes Tend Chat uses, all of them device routes a paired
// `operate` device may call (docs/DASHBOARD.md § Paired devices):
//
// - pairing: POST /auth/devices/request, /auth/devices/token
// - GET /api/device (features), GET /api/device/fleet (computers + helpers)
// - GET /api/device/events (SSE: fetch the fleet when it changed; FleetEvents.swift)
// - POST /api/device/capture (a helper's terminal now)
// - POST /api/device/followup, GET /api/device/followup/{id} (a reply to one
//   helper; needs `[dashboard] allow_session_followup = true`)
// - GET /api/device/work-options, POST /api/device/work (a new task)
//
// Tend for iPhone has the full client (decisions, reviews, task finish);
// this one stays small until the chat needs more.
import Foundation

enum ChatError: Error, LocalizedError, Equatable {
    case signedOut
    case notAllowed
    case off(String)
    case server(Int, String)
    case transport(String)
    case undecodable(String)

    var errorDescription: String? {
        switch self {
        case .signedOut: String(localized: "This device is no longer paired.")
        case .notAllowed: String(localized: "This device may only decide. Pair it again with hosts and new work.")
        case .off(let message), .server(_, let message), .transport(let message): message
        case .undecodable(let message): String(localized: "Unexpected answer: \(message)")
        }
    }
}

struct ChatClient: Sendable {
    let origin: URL
    var token: String?

    /// Only https, or http to this device itself; no path.
    static func origin(from text: String) -> URL? {
        var trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        while trimmed.hasSuffix("/") { trimmed.removeLast() }
        if !trimmed.contains("://") { trimmed = "https://" + trimmed }
        guard let url = URL(string: trimmed), let host = url.host(), !host.isEmpty else { return nil }
        let path = url.path()
        guard path.isEmpty || path == "/" else { return nil }
        switch url.scheme?.lowercased() {
        case "https": return url
        case "http" where host == "127.0.0.1" || host == "localhost": return url
        default: return nil
        }
    }

    private static let session: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.httpShouldSetCookies = false
        configuration.urlCache = nil
        configuration.timeoutIntervalForRequest = 30
        return URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
    }()

    private func send(_ method: String, _ path: String, body: [String: Any]? = nil, authorized: Bool = true, timeout: TimeInterval = 30) async throws -> (Int, Data) {
        var request = URLRequest(url: origin.appending(path: path), timeoutInterval: timeout)
        if let query = path.split(separator: "?", maxSplits: 1).dropFirst().first {
            var components = URLComponents(url: origin, resolvingAgainstBaseURL: false)!
            components.path = String(path.split(separator: "?")[0])
            components.percentEncodedQuery = String(query)
            request.url = components.url
        }
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue("tend-chat", forHTTPHeaderField: "X-Tend-Via")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        }
        if authorized {
            guard let token else { throw ChatError.signedOut }
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        do {
            let (data, response) = try await Self.session.data(for: request)
            guard let http = response as? HTTPURLResponse else { throw ChatError.transport("no HTTP response") }
            if (300..<400).contains(http.statusCode) { throw ChatError.transport(String(localized: "The dashboard answered with a redirect.")) }
            if http.statusCode == 401, authorized { throw ChatError.signedOut }
            return (http.statusCode, data)
        } catch let error as ChatError {
            throw error
        } catch is CancellationError {
            throw CancellationError()
        } catch let error as URLError where error.code == .cancelled {
            throw CancellationError()
        } catch {
            throw ChatError.transport(error.localizedDescription)
        }
    }

    private static func message(_ data: Data, _ status: Int) -> String {
        if let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any], let error = object["error"] as? String {
            return error
        }
        return HTTPURLResponse.localizedString(forStatusCode: status)
    }

    private func check(_ status: Int, _ data: Data) throws {
        switch status {
        case 200..<300: return
        case 403: throw ChatError.notAllowed
        case 501: throw ChatError.off(Self.message(data, status))
        default: throw ChatError.server(status, Self.message(data, status))
        }
    }

    private func decode<T: Decodable>(_ type: T.Type, _ data: Data) throws -> T {
        do { return try JSONDecoder().decode(type, from: data) } catch { throw ChatError.undecodable(String(describing: error)) }
    }

    // MARK: Pairing

    struct PairingRequest: Decodable, Sendable {
        let deviceCode: String
        let userCode: String
        let expiresIn: Int
        let interval: Int
        enum CodingKeys: String, CodingKey {
            case deviceCode = "device_code", userCode = "user_code", expiresIn = "expires_in", interval
        }
    }

    func requestPairing(name: String, platform: String) async throws -> PairingRequest {
        let (status, data) = try await send("POST", "/auth/devices/request", body: ["name": name, "platform": platform, "scope": "operate"], authorized: false, timeout: 8)
        switch status {
        case 201: return try decode(PairingRequest.self, data)
        case 404, 405: throw ChatError.off(String(localized: "This dashboard cannot pair devices. It needs a newer tend with an access token set."))
        default: throw ChatError.server(status, Self.message(data, status))
        }
    }

    /// nil while the person has not approved it yet; the token once they have.
    func pollPairing(deviceCode: String) async throws -> (token: String, operate: Bool)? {
        let (status, data) = try await send("POST", "/auth/devices/token", body: ["device_code": deviceCode], authorized: false)
        switch status {
        case 202: return nil
        case 201:
            struct Issued: Decodable { let token: String; let scope: [String]? }
            let issued = try decode(Issued.self, data)
            return (issued.token, issued.scope?.contains("operate") ?? false)
        default: throw ChatError.server(status, Self.message(data, status))
        }
    }

    func forget() async throws {
        let (status, data) = try await send("POST", "/api/device/forget")
        try check(status, data)
    }

    // MARK: Reading

    func features() async throws -> Set<String> {
        let (status, data) = try await send("GET", "/api/device")
        try check(status, data)
        struct Device: Decodable { let features: [String]? }
        return Set(try decode(Device.self, data).features ?? [])
    }

    /// The fleet; with `chatSince`, also the chat history since that cursor
    /// (`start` asks for a first cursor). An older dashboard ignores the
    /// query and answers without `chat_cursor`.
    func fleet(chatSince: String? = nil) async throws -> WireFleet {
        var path = "/api/device/fleet"
        if let chatSince { path += "?chat_since=\(Self.queryValue(chatSince))" }
        let (status, data) = try await send("GET", path)
        try check(status, data)
        return try decode(WireFleet.self, data)
    }

    /// The cursor is opaque (meant to be URL-safe already): encode anything
    /// outside the unreserved set anyway, so a bad one cannot add a query key.
    static func queryValue(_ text: String) -> String {
        var allowed = CharacterSet.alphanumerics
        allowed.insert(charactersIn: "-._~")
        return text.addingPercentEncoding(withAllowedCharacters: allowed) ?? ""
    }

    func capture(host: String, sessionID: String) async throws -> String {
        let (status, data) = try await send("POST", "/api/device/capture", body: ["host": host, "session_id": sessionID])
        try check(status, data)
        struct Capture: Decodable { let capture: String? }
        return try decode(Capture.self, data).capture ?? ""
    }

    // MARK: Writing

    struct FollowupState: Decodable, Sendable {
        let id: String?
        let state: String
        let phase: String?
        let reason: String?
        /// `pending`, `verified` or `unverified`: whether the computer took
        /// it as the person's own command. Absent from an older dashboard.
        let provenance: String?
        /// Why it is unverified (`hub_not_trusted`, `host_unsupported`, …).
        let provenanceReason: String?

        enum CodingKeys: String, CodingKey {
            case id, state, phase, reason, provenance
            case provenanceReason = "provenance_reason"
        }
    }

    /// A reply to one helper. Queued by the dashboard until it is idle.
    func followup(host: String, sessionID: String, text: String, key: String) async throws -> FollowupState {
        let (status, data) = try await send("POST", "/api/device/followup", body: ["host": host, "session_id": sessionID, "text": text, "idempotency_key": key])
        if status == 409 { return try decode(FollowupState.self, data) }
        try check(status, data)
        return try decode(FollowupState.self, data)
    }

    func followupState(id: String) async throws -> FollowupState {
        let (status, data) = try await send("GET", "/api/device/followup/\(id.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? id)")
        try check(status, data)
        return try decode(FollowupState.self, data)
    }

    struct WorkOptions: Decodable, Sendable {
        let allowed: Bool
        /// The folders new work may start in on that computer.
        let projects: [String]
        /// There are more than the answer lists: find them by name. False
        /// from a dashboard that cannot search.
        let projectsTruncated: Bool
        let pipelines: [String]
        enum CodingKeys: String, CodingKey { case projects, pipelines, allowed = "allow_work_start", projectsTruncated = "projects_truncated" }
        private struct Named: Decodable, Sendable { let name: String }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            allowed = ((try? values.decodeIfPresent(Bool.self, forKey: .allowed)) ?? nil) ?? false
            projects = ((try? values.decodeIfPresent([TendLenient<String>].self, forKey: .projects)) ?? nil)?.compactMap(\.value) ?? []
            projectsTruncated = ((try? values.decodeIfPresent(Bool.self, forKey: .projectsTruncated)) ?? nil) ?? false
            pipelines = ((try? values.decodeIfPresent([TendLenient<Named>].self, forKey: .pipelines)) ?? nil)?.compactMap { $0.value?.name } ?? []
        }
    }

    /// `find` lists the folders matching a name, among all of that computer's.
    func workOptions(host: String, find: String = "") async throws -> WorkOptions {
        func escaped(_ text: String) -> String { text.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? text }
        let search = find.isEmpty ? "" : "&q=\(escaped(find))"
        let (status, data) = try await send("GET", "/api/device/work-options?host=\(escaped(host))\(search)")
        try check(status, data)
        return try decode(WorkOptions.self, data)
    }

    func startWork(host: String, project: String, pipeline: String, request: String, key: String) async throws -> String {
        let (status, data) = try await send("POST", "/api/device/work", body: ["idempotency_key": key, "host": host, "project": project, "pipeline": pipeline, "request": request], timeout: 45)
        try check(status, data)
        struct Started: Decodable { let work: String?; let state: String? }
        let started = try decode(Started.self, data)
        return started.work ?? started.state ?? "started"
    }
}

private final class NoRedirects: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest) async -> URLRequest? {
        nil
    }
}

// MARK: - Wire shapes (GET /api/device/fleet)

struct WireFleet: Decodable, Sendable {
    let hosts: [WireHost]
    /// Where the chat history stands now; nil from a dashboard without it.
    let chatCursor: String?
    /// What happened since the cursor asked with, oldest first.
    let chatEvents: [WireChatEvent]?
    /// Some of that history is gone (restart, expiry, unknown cursor).
    let chatGap: Bool?

    private struct Key: CodingKey {
        let stringValue: String
        var intValue: Int? { nil }
        init(_ string: String) { stringValue = string }
        init?(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { nil }
    }

    /// An answer from before the history (`hosts` alone) reads as before.
    /// One with any of it must have all three, every event whole: the
    /// cursor covers the events, so skipping a broken one and taking the
    /// cursor would lose it for good. Such an answer fails instead, and the
    /// cursor stays where it was.
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: Key.self)
        hosts = try values.decode([WireHost].self, forKey: Key("hosts"))
        func key(_ snake: String, _ camel: String) -> Key? {
            [Key(snake), Key(camel)].first { values.contains($0) && !((try? values.decodeNil(forKey: $0)) ?? true) }
        }
        let keys = (key("chat_cursor", "chatCursor"), key("chat_events", "chatEvents"), key("chat_gap", "chatGap"))
        guard keys.0 != nil || keys.1 != nil || keys.2 != nil else {
            chatCursor = nil; chatEvents = nil; chatGap = nil
            return
        }
        guard let cursorKey = keys.0, let eventsKey = keys.1, let gapKey = keys.2 else {
            throw DecodingError.dataCorrupted(.init(codingPath: values.codingPath, debugDescription: "chat_cursor, chat_events and chat_gap come together"))
        }
        let cursor = try values.decode(String.self, forKey: cursorKey)
        guard !cursor.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: cursorKey, in: values, debugDescription: "empty chat_cursor")
        }
        chatCursor = cursor
        chatEvents = try values.decode([WireChatEvent].self, forKey: eventsKey)
        chatGap = try values.decode(Bool.self, forKey: gapKey)
    }
}

/// One entry of the chat history: the helper as it was when it answered
/// or asked something new. Strict: a broken one fails the whole answer.
struct WireChatEvent: Decodable, Sendable {
    let seq: UInt64
    let host: String
    let agent: WireAgent

    enum CodingKeys: String, CodingKey { case seq, host, agent }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        seq = try values.decode(UInt64.self, forKey: .seq)
        host = try values.decode(String.self, forKey: .host)
        agent = try values.decode(WireAgent.self, forKey: .agent)
        guard !host.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .host, in: values, debugDescription: "empty host")
        }
        guard !agent.sessionID.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .agent, in: values, debugDescription: "no agent_session_id")
        }
    }
}

struct WireHost: Decodable, Sendable {
    let alias: String
    let local: Bool
    let state: String
    let agents: [WireAgent]

    var online: Bool { local || state == "online" }

    enum CodingKeys: String, CodingKey { case alias, local, state, remote }
    private struct Remote: Decodable { let agents: [TendLenient<WireAgent>]? }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        alias = try values.decode(String.self, forKey: .alias)
        local = (try? values.decodeIfPresent(Bool.self, forKey: .local)) ?? false
        state = (try? values.decodeIfPresent(String.self, forKey: .state)) ?? "offline"
        agents = ((try? values.decodeIfPresent(Remote.self, forKey: .remote))?.agents ?? []).compactMap(\.value)
    }
}

struct WireAgent: Decodable, Sendable {
    let kind: String
    let sessionID: String
    let pane: String?
    /// The tmux session it runs in: its room in the chat.
    let tmuxSession: String?
    let cwd: String?
    let state: String
    let awaitingReply: Bool
    /// `awaiting_reply.question`: what it asks, as Tend read it.
    let awaitingQuestion: String?
    /// `awaiting_reply.since`: when it started asking.
    let awaitingSince: Date?
    let lastPrompt: String?
    let lastResponse: String?
    let lastNotification: String?
    let recap: String?
    let aiTitle: String?
    let stateEnteredAt: Date?
    let lastActivityAt: Date?
    let lastResponseAt: Date?

    enum CodingKeys: String, CodingKey {
        case kind, pane, cwd, state, recap
        case sessionID = "agent_session_id"
        case tmuxSession = "tmux_session"
        case awaitingReply = "awaiting_reply"
        case lastPrompt = "last_prompt"
        case lastResponse = "last_response"
        case lastNotification = "last_notification"
        case aiTitle = "ai_title"
        case stateEnteredAt = "state_entered_at"
        case lastActivityAt = "last_activity_at"
        case lastResponseAt = "last_response_at"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        func text(_ key: CodingKeys) -> String? {
            ((try? values.decodeIfPresent(String.self, forKey: key)) ?? nil).flatMap { $0.isEmpty ? nil : $0 }
        }
        kind = text(.kind) ?? "agent"
        sessionID = text(.sessionID) ?? ""
        pane = text(.pane)
        tmuxSession = text(.tmuxSession)
        cwd = text(.cwd)
        state = try values.decode(String.self, forKey: .state)
        awaitingReply = values.contains(.awaitingReply) && !((try? values.decodeNil(forKey: .awaitingReply)) ?? true)
        struct Awaiting: Decodable { let question: String?; let since: String? }
        let awaiting = awaitingReply ? ((try? values.decodeIfPresent(Awaiting.self, forKey: .awaitingReply)) ?? nil) : nil
        awaitingQuestion = awaiting?.question.flatMap { $0.isEmpty ? nil : $0 }
        awaitingSince = awaiting?.since.flatMap { $0.isEmpty ? nil : Timestamp.parse($0) }
        lastPrompt = text(.lastPrompt)
        lastResponse = text(.lastResponse)
        lastNotification = text(.lastNotification)
        recap = text(.recap)
        aiTitle = text(.aiTitle)
        stateEnteredAt = text(.stateEnteredAt).flatMap(Timestamp.parse)
        lastActivityAt = text(.lastActivityAt).flatMap(Timestamp.parse)
        lastResponseAt = text(.lastResponseAt).flatMap(Timestamp.parse)
    }
}

enum Timestamp {
    private final class Parsers: @unchecked Sendable {
        private let lock = NSLock()
        private let fractional: ISO8601DateFormatter = {
            let formatter = ISO8601DateFormatter()
            formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
            return formatter
        }()
        private let whole = ISO8601DateFormatter()
        /// Most timestamps come back unchanged on every poll (hundreds of
        /// helpers, three each): parsing them again was most of decoding.
        private var known: [String: Date] = [:]
        func parse(_ text: String) -> Date? {
            lock.withLock {
                if let date = known[text] { return date }
                guard let date = fractional.date(from: text) ?? whole.date(from: text) else { return nil }
                if known.count > 8_192 { known.removeAll(keepingCapacity: true) }
                known[text] = date
                return date
            }
        }
    }

    private static let parsers = Parsers()
    static func parse(_ text: String) -> Date? { parsers.parse(text) }
}
