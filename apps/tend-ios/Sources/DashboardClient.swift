// The app's only connection: one tend dashboard origin, over HTTPS (plain
// HTTP only to a loopback address), with a paired device's token.
//
// - The origin is a bare scheme://host[:port]; user info, a path, a query
//   or a fragment is refused.
// - No redirect is followed, for pairing and for every authenticated call:
//   the token goes to the origin it was paired with and nowhere else.
// - No cookies: an ephemeral session without a cookie store, so nothing the
//   dashboard's browser sign-in sets can be picked up or sent.
import Foundation

/// A dashboard address the app may talk to.
struct ServerOrigin: Hashable, Sendable, Codable {
    let url: URL

    enum Problem: Error, Equatable {
        case empty, notAnAddress, scheme, plainHTTP, notBare
    }

    /// Accepts `https://host[:port]` (a bare host gets `https://`), and
    /// `http://` only for `127.0.0.1`, `localhost` or `[::1]`.
    init(parsing input: String) throws(Problem) {
        var text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { throw .empty }
        if !text.contains("://") { text = "https://" + text }
        while text.hasSuffix("/") { text.removeLast() }
        guard let components = URLComponents(string: text), let host = components.host, !host.isEmpty else {
            throw .notAnAddress
        }
        guard components.user == nil, components.password == nil,
              components.path.isEmpty, components.query == nil, components.fragment == nil
        else { throw .notBare }
        let scheme = components.scheme?.lowercased()
        switch scheme {
        case "https": break
        case "http":
            guard ["127.0.0.1", "localhost", "::1", "[::1]"].contains(host.lowercased()) else { throw .plainHTTP }
        default: throw .scheme
        }
        var canonical = URLComponents()
        canonical.scheme = scheme
        canonical.host = host.lowercased()
        canonical.port = components.port
        guard let url = canonical.url else { throw .notAnAddress }
        self.url = url
    }

    var display: String { url.absoluteString }

    func endpoint(_ path: String) -> URL {
        URL(string: url.absoluteString + path)!
    }
}

extension ServerOrigin.Problem: LocalizedError {
    var errorDescription: String? {
        switch self {
        case .empty: String(localized: "Enter your dashboard's address.")
        case .notAnAddress: String(localized: "That is not a web address.")
        case .scheme: String(localized: "Use an https:// address.")
        case .plainHTTP: String(localized: "Use https://. Plain http:// works only for this device itself (127.0.0.1).")
        case .notBare: String(localized: "Enter only the address, like https://tend.example.com, without a path.")
        }
    }
}

/// What a dashboard call can end in, worded for the person.
enum DashboardError: Error, Equatable, LocalizedError {
    /// The device token was refused: removed, expired, or another daemon.
    case signedOut
    /// The dashboard has no device pairing (an older tend, or no token set).
    case pairingUnavailable
    case redirected
    /// The server refused with this message (and status).
    case server(Int, String)
    case transport(String)
    /// The request got no answer in time: a transport failure with its
    /// own identity, so a screen (and a UI test) can tell it from the
    /// rest without reading the localized message.
    case timedOut(String)
    case undecodable(String)
    /// This device's scope does not cover it.
    case notAllowed
    /// The dashboard does not allow starting work (`allow_work_start`).
    case workStartOff
    /// Looks Good on a result that changed since it was shown (409).
    case resultChanged
    /// A decision settled without this one (409 with a receipt): someone
    /// decided it first, or it changed since it was read. Nothing of it
    /// was recorded (`decision_submission_v1`).
    case decided(DecisionReceipt)

    /// A failure to get any answer: unreachable, dropped or timed out.
    static func isTransport(_ error: Error) -> Bool {
        switch error {
        case DashboardError.transport, DashboardError.timedOut: true
        default: false
        }
    }

    var errorDescription: String? {
        switch self {
        case .signedOut: String(localized: "This device is no longer paired. Pair it again.")
        case .pairingUnavailable: String(localized: "This dashboard cannot pair devices. It needs a newer tend with an access token set.")
        case .redirected: String(localized: "The dashboard answered with a redirect. Tend only talks to the exact address you paired with.")
        case .server(_, let message): message
        case .transport(let message), .timedOut(let message): message
        case .undecodable(let message): String(localized: "Unexpected answer from the dashboard: \(message)")
        case .notAllowed: String(localized: "This device may only decide. Pair it again with hosts and new work to see this.")
        case .workStartOff: String(localized: "Starting work is turned off on this dashboard ([dashboard] allow_work_start).")
        case .resultChanged: String(localized: "This result changed since it was shown; look again.")
        case .decided(let receipt): receipt.text
        }
    }
}

/// What the host says became of one decision (`decision_submission_v1`,
/// crates/tend/src/dashboard/decision_submit.rs).
struct DecisionReceipt: Decodable, Equatable, Sendable {
    /// `recorded`, `recorded_earlier`, `answered_elsewhere`, `changed`
    /// or `pending`; a check (`decision_submission_check_v1`) also says
    /// `gone` or `unknown`.
    let state: String
    /// The key this receipt is for.
    let submission: String?
    let outcome: String?
    let answer: String?
    let note: String?
    let detail: String?
    let by: String?
    var host: String?

    /// The words for the card.
    var text: String {
        let said = answer ?? note ?? detail ?? ""
        let who = by.map { " (\($0))" } ?? ""
        switch state {
        case "recorded": return String(localized: "Recorded.")
        case "changed": return String(localized: "This changed since you opened it. Read it again; your draft is kept.")
        case "recorded_earlier":
            return said.isEmpty ? String(localized: "Your earlier answer was recorded.") : String(localized: "Your earlier answer was recorded: \(said)")
        case "pending": return DecisionReceipt.stillPending
        default:
            let text = (said + who).trimmingCharacters(in: .whitespaces)
            return text.isEmpty ? String(localized: "Answered elsewhere.") : String(localized: "Answered elsewhere: \(text)")
        }
    }

    static let stillPending = String(localized: "Still pending — not confirmed yet. Your draft is kept; send it again to retry.")
}

/// `POST /auth/devices/request`.
struct PairingRequest: Decodable, Sendable {
    let deviceCode: String
    let userCode: String
    let expiresIn: Int
    let interval: Int
    let workStart: Bool?

    enum CodingKeys: String, CodingKey {
        case workStart = "work_start"
        case deviceCode = "device_code", userCode = "user_code", expiresIn = "expires_in", interval
    }
}

struct PairedDevice: Codable, Hashable, Sendable {
    let id: String
    let name: String
}

enum PairingPoll: Sendable {
    case pending
    case issued(PairedDevice, token: String, scope: DeviceScope)
}

/// What a paired device may do. An older dashboard names no scope: decide.
enum DeviceScope: String, Codable, Sendable, Hashable {
    /// Read and answer what needs the person.
    case decide
    /// Also see every host and agent, read recent output, start new work.
    case operate

    init(names: [String]?) {
        self = names?.contains("operate") == true ? .operate : .decide
    }
}

/// `GET /api/device`.
struct DeviceInfo: Decodable, Sendable {
    let device: PairedDevice
    let scope: DeviceScope
    /// What this dashboard serves an `operate` device beyond the hosts:
    /// `capture` (recent output), `work` (start work). Absent on a dashboard
    /// that has neither yet.
    let features: Set<String>
    /// Whether this dashboard sends notifications; nil from a tend that
    /// cannot.
    let push: PushSupport?

    struct PushSupport: Decodable, Sendable, Equatable {
        let enabled: Bool
        let contentAllowed: Bool
        let environments: [String]

        enum CodingKeys: String, CodingKey {
            case enabled, environments
            case contentAllowed = "content_allowed"
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            enabled = (try? values.decode(Bool.self, forKey: .enabled)) ?? false
            contentAllowed = (try? values.decode(Bool.self, forKey: .contentAllowed)) ?? false
            environments = (try? values.decode([String].self, forKey: .environments)) ?? []
        }

        init(enabled: Bool, contentAllowed: Bool, environments: [String]) {
            self.enabled = enabled
            self.contentAllowed = contentAllowed
            self.environments = environments
        }
    }

    /// What the host holds for this device, when it says: `.some(nil)` is
    /// "no registration", `nil` a tend too old to say.
    let pushRegistration: HostPushRegistration??

    /// This device's registration as the host stores it.
    struct HostPushRegistration: Decodable, Sendable, Equatable {
        /// Hex of the first 16 bytes of SHA-256(token NUL environment NUL
        /// channel NUL): see `AppModel.registrationFingerprint`.
        let registration: String
        /// The content this device asked for.
        let content: Bool
    }

    enum CodingKeys: String, CodingKey {
        case device, scope, features, push
        case pushRegistration = "push_registration"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        device = try values.decode(PairedDevice.self, forKey: .device)
        scope = DeviceScope(names: try? values.decodeIfPresent([String].self, forKey: .scope))
        features = Set(((try? values.decodeIfPresent([String].self, forKey: .features)) ?? nil) ?? [])
        push = (try? values.decodeIfPresent(PushSupport.self, forKey: .push)) ?? nil
        if values.contains(.pushRegistration) {
            // Unreadable reads as unknown, never as "registered".
            pushRegistration = (try? values.decodeNil(forKey: .pushRegistration)) == true
                ? .some(nil)
                : (try? values.decode(HostPushRegistration.self, forKey: .pushRegistration)).map { .some($0) }
        } else {
            pushRegistration = nil
        }
    }
}

/// What `POST /api/device/push` answered.
enum PushRegistration: Equatable, Sendable {
    /// The host does not send to this phone (push off, or this build's
    /// environment is not one its key serves).
    case off(reason: String)
    case on(PushBinding)
}

struct TaskLaunchOptions: Decodable, Sendable, Equatable {
    struct Agent: Decodable, Sendable, Equatable, Identifiable {
        let id: String
        let label: String
    }

    let agents: [Agent]
    let defaultAgent: String?

    enum CodingKeys: String, CodingKey {
        case agents
        case defaultAgent = "default_agent"
    }
}

/// What a host offers new work from the phone (`GET
/// /api/device/work-options`): whether it is allowed, the pipelines (teams)
/// and the project folders.
struct WorkOptions: Decodable, Sendable, Equatable {
    struct Pipeline: Decodable, Sendable, Equatable, Hashable, Identifiable {
        let name: String
        let description: String?
        let agents: Int
        var id: String { name }

        enum CodingKeys: String, CodingKey { case name, description, agents }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            name = try values.decode(String.self, forKey: .name)
            description = (try? values.decodeIfPresent(String.self, forKey: .description)) ?? nil
            struct Any_: Decodable, Sendable {}
            agents = (try? values.decode(Int.self, forKey: .agents))
                ?? (try? values.decode([TendLenient<Any_>].self, forKey: .agents).count) ?? 0
        }

        init(name: String, description: String? = nil, agents: Int = 1) {
            self.name = name
            self.description = description
            self.agents = agents
        }
    }

    let pipelines: [Pipeline]
    /// The folders new work may start in there: folders its agents use.
    let projects: [String]
    /// There are more than the answer lists: find them by name. False from
    /// a dashboard that cannot search.
    let projectsTruncated: Bool
    let task: TaskLaunchOptions?
    /// Whether the dashboard allows starting work at all.
    let allowed: Bool

    enum CodingKeys: String, CodingKey {
        case pipelines, projects, task
        case projectsTruncated = "projects_truncated"
        case allowed = "allow_work_start"
    }

    init(pipelines: [Pipeline], projects: [String], allowed: Bool = true, task: TaskLaunchOptions? = nil, projectsTruncated: Bool = false) {
        self.pipelines = pipelines
        self.projects = projects
        self.projectsTruncated = projectsTruncated
        self.task = task
        self.allowed = allowed
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        let listed = ((try? values.decodeIfPresent([TendLenient<Pipeline>].self, forKey: .pipelines)) ?? nil) ?? []
        pipelines = listed.compactMap(\.value)
        projects = ((try? values.decodeIfPresent([String].self, forKey: .projects)) ?? nil) ?? []
        projectsTruncated = ((try? values.decodeIfPresent(Bool.self, forKey: .projectsTruncated)) ?? nil) ?? false
        task = try values.decodeIfPresent(TaskLaunchOptions.self, forKey: .task)
        allowed = ((try? values.decodeIfPresent(Bool.self, forKey: .allowed)) ?? nil) ?? false
    }

    /// The folder chosen once a search listed `found`: the one the person
    /// `picked` by hand, else the only match. Several choose none (""), the
    /// form's own choice before the search included, so a task never starts
    /// in a folder the person did not pick.
    static func chosen(among found: [String], picked: String) -> String {
        if found.contains(picked) { return picked }
        return found.count == 1 ? found[0] : ""
    }

    /// The first folders again once the search is cleared, with the one
    /// found by it still listed.
    func listed(keeping folder: String) -> [String] {
        folder.isEmpty || projects.contains(folder) ? projects : [folder] + projects
    }
}

/// `POST /api/device/work`, as the phone sends it: what to do, where and
/// with which team. The dashboard mints the Work id.
struct StartWorkRequest: Sendable, Hashable {
    /// One per Start; a retry sends the same key.
    var idempotencyKey: String
    var host: String
    var project: String
    var pipeline: String?
    var request: String
    var agent: String? = nil
    var worktree: Bool = false
    var sharedCheckout: Bool = false
    var bypassPermissions: Bool = false
    var expectHead: String? = nil
    var previewReceipt: String? = nil

    var bodyJSON: [String: Any] {
        if let taskJSON {
            return ["idempotency_key": idempotencyKey, "task": taskJSON]
        }
        return ["idempotency_key": idempotencyKey, "host": host, "project": project, "pipeline": pipeline ?? "", "request": request]
    }

    var taskJSON: [String: Any]? {
        guard let agent else { return nil }
        var body: [String: Any] = [
            "host": host, "project": project, "agent": agent, "request": request,
            "worktree": worktree, "shared_checkout": sharedCheckout,
        ]
        if bypassPermissions { body["bypass_permissions"] = true }
        if let expectHead { body["expect_head"] = expectHead }
        if let previewReceipt { body["preview_receipt"] = previewReceipt }
        return body
    }
}

struct TaskPreview: Decodable, Sendable, Equatable {
    struct Blocked: Decodable, Sendable, Equatable {
        let message: String
    }
    let base: String?
    let source: String?
    let blocked: Blocked?
    let recommendWorktree: Bool
    let headCommit: String?
    let previewReceipt: String?
    let dirty: Bool
    let busy: Bool
    let busyTitles: [String]
    let worktreeBlocked: String?
    /// "What you'll see next"; absent from an older dashboard.
    var firstRun: [TendFirstRun.Step]? = nil

    enum CodingKeys: String, CodingKey {
        case base, source, blocked, dirty, busy
        case firstRun = "first_run"
        case busyTitles = "busy_titles"
        case recommendWorktree = "recommend_worktree"
        case headCommit = "head_commit"
        case previewReceipt = "preview_receipt"
        case worktreeBlocked = "worktree_blocked"
    }
}

struct StartedWork: Decodable, Sendable {
    struct Receipt: Decodable, Sendable {
        let workspaceID: String
        let needsYou: Bool

        enum CodingKeys: String, CodingKey {
            case workspaceID = "workspace_id"
            case needsYou = "needs_you"
        }
    }

    let state: String
    let work: String?
    let detail: String?
    let task: Receipt?

    var boardID: String? {
        guard let task, let work else { return nil }
        return "work:\(task.workspaceID)/\(work)"
    }
}

/// One host's part of `GET /api/decisions`.
struct HostQueue: Decodable, Hashable, Sendable, Identifiable {
    let alias: String
    let nodeID: String?
    let local: Bool
    let control: Bool
    let decidesReviews: Bool
    let covers: [String]
    let unavailable: [String]
    let queue: TendPendingQueue
    /// Questions nobody can answer can be kept here (`subject_check_v1`).
    var subjectCheck = false
    let recoversStarts: Bool
    /// And closed, while the host's `[review] close_unanswerable` is on.
    var closeUnanswerable = false
    /// The questions its asker declared FYI (`attention: "fyi"`), read
    /// from the raw entries: absent (an older tendd) is a decision.
    var fyiRequests: Set<String> = []
    /// How many external participants' items (and outbound approvals) wait
    /// on this host: a count only. tendd never sends a device those cards,
    /// so they are decided on the web or Mac. 0 from an older tendd.
    var externalWaiting = 0
    /// This host takes an explicit approval from a paired device with
    /// operate access as the owner's own verified decision
    /// (`owner_approvals`; docs/design/paired-device-provenance.md).
    var ownerApprovals = false
    /// The dashboard signs this device's approvals for its Fleet hosts
    /// (`GET /api/decisions`' top-level `remote_approvals`), copied onto
    /// each section.
    var remoteApprovals = false

    var id: String { alias }

    /// Whether an approval card here is approved or declined from this
    /// device: its own host's, or another host that takes the owner's
    /// verified decision while this dashboard signs it.
    var approvesHere: Bool { local || (control && ownerApprovals && remoteApprovals) }

    enum CodingKeys: String, CodingKey {
        case alias, local, control, covers, unavailable, queue
        case ownerApprovals = "owner_approvals"
        case nodeID = "node_id"
        case decidesReviews = "decides_reviews"
        case recoversStarts = "recovers_starts"
        case subjectCheck = "subject_check"
        case closeUnanswerable = "close_unanswerable"
        case externalWaiting = "external_waiting"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        alias = try values.decode(String.self, forKey: .alias)
        nodeID = try? values.decodeIfPresent(String.self, forKey: .nodeID)
        local = (try? values.decodeIfPresent(Bool.self, forKey: .local)) ?? false
        control = (try? values.decodeIfPresent(Bool.self, forKey: .control)) ?? false
        decidesReviews = (try? values.decodeIfPresent(Bool.self, forKey: .decidesReviews)) ?? local
        recoversStarts = (try? values.decodeIfPresent(Bool.self, forKey: .recoversStarts)) ?? false
        covers = (try? values.decodeIfPresent([String].self, forKey: .covers)) ?? []
        unavailable = (try? values.decodeIfPresent([String].self, forKey: .unavailable)) ?? []
        // A section whose queue cannot be read is an error, never an empty
        // queue: "nothing needs you" must mean that.
        queue = try values.decode(TendPendingQueue.self, forKey: .queue)
        subjectCheck = (try? values.decodeIfPresent(Bool.self, forKey: .subjectCheck)) ?? nil ?? false
        closeUnanswerable = (try? values.decodeIfPresent(Bool.self, forKey: .closeUnanswerable)) ?? nil ?? false
        externalWaiting = max(0, (try? values.decodeIfPresent(Int.self, forKey: .externalWaiting)) ?? nil ?? 0)
        ownerApprovals = (try? values.decodeIfPresent(Bool.self, forKey: .ownerApprovals)) ?? nil ?? false
        let raw = (try? values.decodeIfPresent(AttentionList.self, forKey: .queue)) ?? nil
        fyiRequests = Set(raw?.items.compactMap { $0.value?.fyiRequest } ?? [])
    }

    /// Just each entry's kind, request id and `attention`.
    private struct AttentionList: Decodable {
        let items: [TendLenient<Attention>]
        enum CodingKeys: String, CodingKey { case items }
        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            items = (try? values.decodeIfPresent([TendLenient<Attention>].self, forKey: .items)) ?? nil ?? []
        }
    }

    private struct Attention: Decodable, Sendable {
        let kind: String?
        let requestID: String?
        let attention: String?
        enum CodingKeys: String, CodingKey { case kind, attention, requestID = "request_id" }

        var fyiRequest: String? {
            kind == "human_request" && attention == "fyi" ? requestID : nil
        }
    }
}

/// One host's part of `GET /api/decisions/history`.
struct HostHistory: Decodable, Hashable, Sendable, Identifiable {
    let alias: String
    let local: Bool
    let unavailable: [String]
    let history: TendDecisionHistory
    let canFinishTasks: Bool

    var id: String { alias }

    enum CodingKeys: String, CodingKey {
        case alias, local, unavailable, history
        case canFinishTasks = "can_finish_tasks"
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        alias = try values.decode(String.self, forKey: .alias)
        local = (try? values.decodeIfPresent(Bool.self, forKey: .local)) ?? false
        unavailable = (try? values.decodeIfPresent([String].self, forKey: .unavailable)) ?? []
        history = try values.decode(TendDecisionHistory.self, forKey: .history)
        canFinishTasks = try values.decodeIfPresent(Bool.self, forKey: .canFinishTasks) ?? local
    }
}

private struct Hosts<Section: Decodable>: Decodable {
    let hosts: [Section]
}

/// Refuses every redirect: the request fails instead of following it.
private final class NoRedirects: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest
    ) async -> URLRequest? {
        nil
    }
}

struct DashboardClient: Sendable {
    /// Unit tests answer requests with a `URLProtocol` stub; set before the
    /// first request. Never set by the app.
    nonisolated(unsafe) static var testProtocolClasses: [AnyClass]?

    let origin: ServerOrigin
    /// The device token; nil before pairing.
    var token: String?

    private static let session: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.httpShouldSetCookies = false
        configuration.httpCookieAcceptPolicy = .never
        configuration.urlCache = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = 30
        if let stub = testProtocolClasses { configuration.protocolClasses = stub }
        return URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
    }()

    private func send(_ method: String, _ path: String, body: [String: Any]? = nil, authorized: Bool, via: String? = nil, timeout: TimeInterval = 30) async throws -> (Int, Data) {
        var request = URLRequest(url: origin.endpoint(path), timeoutInterval: timeout)
        request.httpMethod = method
        // Recorded in the decision's audit line on the host.
        if let via { request.setValue(via, forHTTPHeaderField: "X-Tend-Via") }
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        }
        if authorized {
            guard let token else { throw DashboardError.signedOut }
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await Self.session.data(for: request)
        } catch let error as URLError where error.code == .cancelled {
            throw CancellationError()
        } catch let error as URLError where error.code == .timedOut {
            throw DashboardError.timedOut(error.localizedDescription)
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw DashboardError.transport(error.localizedDescription)
        }
        guard let http = response as? HTTPURLResponse else { throw DashboardError.transport("no HTTP response") }
        if (300..<400).contains(http.statusCode) { throw DashboardError.redirected }
        return (http.statusCode, data)
    }

    private static func message(_ data: Data, _ status: Int) -> String {
        if let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let error = object["error"] as? String {
            return error
        }
        return HTTPURLResponse.localizedString(forStatusCode: status)
    }

    private func decode<T: Decodable>(_ type: T.Type, _ data: Data) throws -> T {
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw DashboardError.undecodable(String(describing: error))
        }
    }

    /// For an authenticated call: 401 means this device is gone.
    private func check(_ status: Int, _ data: Data) throws {
        switch status {
        case 200..<300: return
        case 401: throw DashboardError.signedOut
        default: throw DashboardError.server(status, Self.message(data, status))
        }
    }

    // MARK: Pairing

    func requestPairing(name: String, platform: String, scope: DeviceScope) async throws -> PairingRequest {
        let (status, data) = try await send("POST", "/auth/devices/request", body: ["name": name, "platform": platform, "scope": scope.rawValue], authorized: false, timeout: 8)
        switch status {
        case 201: return try decode(PairingRequest.self, data)
        case 404, 405: throw DashboardError.pairingUnavailable
        default: throw DashboardError.server(status, Self.message(data, status))
        }
    }

    func pollPairing(deviceCode: String) async throws -> PairingPoll {
        let (status, data) = try await send("POST", "/auth/devices/token", body: ["device_code": deviceCode], authorized: false)
        switch status {
        case 202: return .pending
        case 201:
            struct Issued: Decodable { let device: PairedDevice; let token: String; let scope: [String]? }
            let issued = try decode(Issued.self, data)
            return .issued(issued.device, token: issued.token, scope: DeviceScope(names: issued.scope))
        case 404, 405: throw DashboardError.pairingUnavailable
        default: throw DashboardError.server(status, Self.message(data, status))
        }
    }

    /// Unpair this device on the dashboard (Sign out).
    func forget() async throws {
        let (status, data) = try await send("POST", "/api/device/forget", authorized: true)
        try check(status, data)
    }

    // MARK: Decisions

    func queue(limit: Int = 100) async throws -> [HostQueue] {
        let (status, data) = try await send("GET", "/api/decisions?limit=\(limit)", authorized: true)
        try check(status, data)
        let hosts = try decode(Hosts<HostQueue>.self, data).hosts
        let remote = (try? JSONDecoder().decode(RemoteApprovals.self, from: data))?.remoteApprovals ?? false
        return hosts.map { section in
            var section = section
            section.remoteApprovals = remote
            return section
        }
    }

    /// `GET /api/decisions`' `remote_approvals`: absent (an older tend) is no.
    private struct RemoteApprovals: Decodable {
        let remoteApprovals: Bool?
        enum CodingKeys: String, CodingKey { case remoteApprovals = "remote_approvals" }
    }

    func history(limit: Int = 100) async throws -> [HostHistory] {
        // tend's own closures too, with why (an older dashboard ignores it).
        let (status, data) = try await send("GET", "/api/decisions/history?limit=\(limit)&closures=true", authorized: true)
        try check(status, data)
        return try decode(Hosts<HostHistory>.self, data).hosts
    }

    func resolvePermission(_ approval: TendProviderApproval, choice: TendProviderApproval.Choice) async throws {
        let body = ["session_id": approval.sessionID, "choice": choice.rawValue]
        let (status, data) = try await send("POST", "/api/decisions/provider-permissions/\(Self.segment(approval.id))", body: body, authorized: true)
        try check(status, data)
    }

    /// Answer (or decline) a question addressed to the person. With a
    /// `submission` key (`decision_submission_v1`) the host answers for that
    /// key on every retry, and refuses an answer to an older `generation`.
    /// An approval card takes `approval` (`approved` or `declined`): on
    /// another host only that explicit decision is recorded, as the owner's
    /// verified one.
    @discardableResult
    func answer(requestID: String, answer: String, declined: Bool, approval: String? = nil, host: String?, via: String? = nil, submission: String? = nil, generation: UInt64? = nil) async throws -> DecisionReceipt? {
        var body: [String: Any] = ["answer": answer, "declined": declined]
        if let approval { body["approval"] = approval }
        if let host { body["host"] = host }
        if let submission { body["submission"] = submission }
        if let generation { body["generation"] = generation }
        let (status, data) = try await send("POST", "/api/decisions/requests/\(Self.segment(requestID))", body: body, authorized: true, via: via)
        return try decided(status, data, submission: submission)
    }

    /// A decision's answer: its receipt when the host sends one; a 409
    /// receipt (decided otherwise, or changed) is thrown as `.decided`. A
    /// keyed decision is recorded only by a receipt saying so for its key:
    /// anything else that is not a refusal (a 202, an empty or foreign 2xx)
    /// is thrown as a 503, not confirmed.
    private func decided(_ status: Int, _ data: Data, submission: String?) throws -> DecisionReceipt? {
        struct Answer: Decodable { let receipt: DecisionReceipt? }
        let receipt = (try? JSONDecoder().decode(Answer.self, from: data))?.receipt
        if status == 409, let receipt, receipt.state != "pending" { throw DashboardError.decided(receipt) }
        try check(status, data)
        if let submission, receipt?.state != "recorded" || receipt?.submission != submission {
            throw DashboardError.server(503, DecisionReceipt.stillPending)
        }
        return receipt
    }

    /// `POST /api/decisions/submissions`: what became of a decision kept
    /// across a relaunch, read by its key without sending it again
    /// (`decision_submission_check_v1`).
    func checkSubmission(_ kept: KeptDecision) async throws -> DecisionReceipt? {
        var body: [String: Any] = ["kind": kept.kind.rawValue, "id": kept.item, "submission": kept.submission]
        if let host = kept.host { body["host"] = host }
        if let hostNode = kept.hostNode { body["host_node"] = hostNode }
        if let generation = kept.generation { body["generation"] = generation }
        let (status, data) = try await send("POST", "/api/decisions/submissions", body: body, authorized: true)
        try check(status, data)
        struct Answer: Decodable { let receipt: DecisionReceipt? }
        return (try? JSONDecoder().decode(Answer.self, from: data))?.receipt
    }

    /// `POST /api/decisions/keep`: keep a question nobody can answer in
    /// Your turn through its current episode (this host only).
    func keep(requestID: String, episode: String, host: String? = nil) async throws {
        var body: [String: Any] = ["request_id": requestID, "episode": episode]
        if let host { body["host"] = host }
        let (status, data) = try await send("POST", "/api/decisions/keep", body: body, authorized: true)
        try check(status, data)
    }

    /// `POST /api/decisions/close-unanswerable`: close exactly these pairs
    /// on one host (`host`, or the dashboard's own when nil); what was
    /// skipped comes back.
    func closeUnanswerable(_ items: [(requestID: String, episode: String)], host: String? = nil) async throws -> TendCloseOutcome {
        var body: [String: Any] = [
            "items": items.map { ["request_id": $0.requestID, "episode": $0.episode] },
            "by_label": "ios",
        ]
        if let host { body["host"] = host }
        let (status, data) = try await send("POST", "/api/decisions/close-unanswerable", body: body, authorized: true)
        try check(status, data)
        return try decode(TendCloseOutcome.self, data)
    }

    /// `POST /api/decisions/seen`: Seen on an FYI (`host` for another
    /// Fleet host, nil for the dashboard's own). Records who saw it and
    /// completes it, with no wake. A refusal (409 a decision or already
    /// answered, 403 a host that cannot take it) comes back with its
    /// message.
    func seen(requestID: String, host: String? = nil) async throws {
        var body: [String: Any] = ["request_id": requestID]
        if let host { body["host"] = host }
        let (status, data) = try await send("POST", "/api/decisions/seen", body: body, authorized: true)
        try check(status, data)
    }

    /// Decide a result: accept (optionally with one of its options), send it
    /// back with a note, or withdraw it. `submission` and `generation` as
    /// for an answer.
    @discardableResult
    func review(id: String, disposition: TendReviewDisposition, note: String?, option: String?, host: String?, via: String? = nil, submission: String? = nil, generation: UInt64? = nil) async throws -> DecisionReceipt? {
        try await reviewDecided(id: id, disposition: disposition, note: note, option: option, host: host, via: via, submission: submission, generation: generation).receipt
    }

    /// [`review`], also with the item as decided: what accepting it did to
    /// its task (`work_close`).
    func reviewDecided(id: String, disposition: TendReviewDisposition, note: String?, option: String?, host: String?, via: String? = nil, submission: String? = nil, generation: UInt64? = nil) async throws -> (receipt: DecisionReceipt?, item: TendReviewItem?) {
        var body: [String: Any] = ["disposition": disposition.rawValue]
        if let note, !note.isEmpty { body["note"] = note }
        if let option { body["option"] = option }
        if let host { body["host"] = host }
        if let submission { body["submission"] = submission }
        if let generation { body["generation"] = generation }
        let (status, data) = try await send("POST", "/api/decisions/reviews/\(Self.segment(id))", body: body, authorized: true, via: via)
        let receipt = try decided(status, data, submission: submission)
        struct Answer: Decodable { let review: TendReviewItem? }
        return (receipt, (try? JSONDecoder().decode(Answer.self, from: data))?.review)
    }

    /// `POST /api/device/tasks/{workspace}/{work}/pr|cleanup`: Create PR or
    /// Clean up on an accepted task, previewed without a token and done with
    /// the preview's. 409 means the task changed since the preview; 403 that
    /// this device only decides.
    func taskFinish<Value: Decodable>(_ command: String, workspace: String, work: String, host: String?, token: String?) async throws -> Value {
        var body: [String: Any] = token.map { ["token": $0] } ?? ["dry_run": true]
        if let host { body["host"] = host }
        let path = "/api/device/tasks/\(Self.segment(workspace))/\(Self.segment(work))/\(command)"
        let (status, data) = try await send("POST", path, body: body, authorized: true, timeout: 145)
        if status == 403 { throw DashboardError.notAllowed }
        if (200..<300).contains(status) || [409, 422, 503].contains(status) {
            if let failure = try? JSONDecoder().decode(TendTaskFinish.Failure.self, from: data) { throw failure }
        }
        try check(status, data)
        return try decode(Value.self, data)
    }

    /// `GET /api/decisions/reviews/{id}/evidence`: what a reported result
    /// changed, read on the host that holds it (`host` only for a review on
    /// another Fleet host). 403 is an observe-only host's refusal, said in
    /// its own words.
    func reviewEvidence(id: String, host: String?) async throws -> ReviewEvidence {
        var path = "/api/decisions/reviews/\(Self.segment(id))/evidence"
        if let host { path += "?host=\(Self.segment(host))" }
        let (status, data) = try await send("GET", path, authorized: true)
        try check(status, data)
        return try decode(ReviewEvidence.self, data)
    }

    // MARK: The device

    /// `GET /api/device`: who this device is and what it may do.
    func device() async throws -> DeviceInfo {
        let (status, data) = try await send("GET", "/api/device", authorized: true)
        try check(status, data)
        return try decode(DeviceInfo.self, data)
    }

    // MARK: Notifications

    /// `POST /api/device/push`: this phone's APNs token, for this build's
    /// environment. 404 from a tend without push.
    func registerPush(token: String, environment: String, content: Bool) async throws -> PushRegistration {
        let (status, data) = try await send("POST", "/api/device/push", body: ["token": token, "environment": environment, "content": content], authorized: true)
        if status == 404 { return .off(reason: "unsupported") }
        try check(status, data)
        struct Answer: Decodable {
            let enabled: Bool
            let reason: String?
            let content: Bool?
            let channel: String?
            let refKey: String?
            enum CodingKeys: String, CodingKey { case enabled, reason, content, channel, refKey = "ref_key" }
        }
        let answer = try decode(Answer.self, data)
        guard answer.enabled else { return .off(reason: answer.reason ?? "off") }
        guard let channel = answer.channel, !channel.isEmpty,
              let key = answer.refKey.flatMap({ Data(base64Encoded: $0) }), key.count >= 16
        else { throw DashboardError.server(status, "the dashboard's push answer is incomplete") }
        return .on(PushBinding(channel: channel, refKey: key, content: answer.content ?? false))
    }

    /// `POST /api/device/push/remove`: stop notifying this phone.
    func removePush() async throws {
        let (status, data) = try await send("POST", "/api/device/push/remove", authorized: true)
        if status == 404 { return }
        try check(status, data)
    }

    // MARK: Hosts, agents, work (the `operate` scope)

    /// `GET /api/device/fleet`: every host and its agents, cut down for a
    /// device. 403 means this device may only decide (never "signed out").
    func fleet() async throws -> FleetSnapshot {
        let (status, data) = try await send("GET", "/api/device/fleet", authorized: true)
        if status == 403 { throw DashboardError.notAllowed }
        try check(status, data)
        return try decode(FleetSnapshot.self, data)
    }

    func decisionBoard() async throws -> DeviceHome {
        let (status, data) = try await send("GET", "/api/decisions/turn", authorized: true)
        try check(status, data)
        return try decode(DeviceHome.self, data)
    }

    func setOutside(_ card: TendOutsideCard, recheck: Date?, note: String) async throws {
        let (status, data) = try await send("POST", "/api/decisions/outside", body: card.wire(recheck: recheck, note: note), authorized: true, timeout: 35)
        try check(status, data)
    }

    func triage(_ cards: [TurnTriageTarget], action: TurnTriageAction) async throws -> [TurnTriageReceipt] {
        let (status, data) = try await send("POST", "/api/decisions/triage", body: action.wire(cards: cards), authorized: true, timeout: 35)
        try check(status, data)
        return try decode([TurnTriageReceipt].self, data)
    }

    func older(_ request: TendOlderRequest) async throws -> TendOlderOutcome {
        let (status, data) = try await send("POST", "/api/decisions/older", body: request.wire, authorized: true, timeout: 35)
        try check(status, data)
        return try decode(TendOlderOutcome.self, data)
    }

    func setLater(_ card: LaterCard, choice: String?) async throws {
        let calendar = Calendar.current
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: Date())
            .flatMap { calendar.date(bySettingHour: 9, minute: 0, second: 0, of: $0) }
            .map { ISO8601DateFormatter().string(from: $0) }
        let body: [String: Any] = [
            "id": card.id, "revision": card.revision,
            "choice": choice as Any? ?? NSNull(),
            "tomorrow": tomorrow as Any? ?? NSNull(),
        ]
        let (status, data) = try await send("POST", "/api/decisions/later", body: body, authorized: true)
        try check(status, data)
    }

    /// `GET /api/device/home`: Home's board as tendd computes it (Work
    /// units, decisions, folds, backlog). 403 means this device may only
    /// decide.
    func home() async throws -> DeviceHome {
        let (status, data) = try await send("GET", "/api/device/home", authorized: true)
        if status == 403 { throw DashboardError.notAllowed }
        try check(status, data)
        return try decode(DeviceHome.self, data)
    }

    /// `POST /api/device/home/reviewed`: Looks Good on a finished unit, for
    /// the result named by `reviewKey`. 409 means it changed since it was
    /// shown; 404 that it left the board; 403 that this device only decides.
    func markReviewed(id: String, reviewKey: String) async throws {
        let body: [String: Any] = ["id": id, "review_key": reviewKey]
        let (status, data) = try await send("POST", "/api/device/home/reviewed", body: body, authorized: true)
        switch status {
        case 403: throw DashboardError.notAllowed
        case 409: throw DashboardError.resultChanged
        default: try check(status, data)
        }
    }

    /// `POST /api/device/capture`: the recent output of one agent's pane,
    /// named by its session id.
    func capture(host: String, sessionID: String) async throws -> String {
        let body: [String: Any] = ["host": host, "session_id": sessionID]
        let (status, data) = try await send("POST", "/api/device/capture", body: body, authorized: true)
        if status == 403 { throw DashboardError.notAllowed }
        try check(status, data)
        struct Capture: Decodable { let capture: String? }
        return try decode(Capture.self, data).capture ?? ""
    }

    /// `GET /api/device/work-options`: the projects and pipelines new work
    /// can start with on that host. `find` lists the folders matching a name.
    func workOptions(host: String, find: String = "") async throws -> WorkOptions {
        func escaped(_ text: String) -> String { text.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? text }
        let search = find.isEmpty ? "" : "&q=\(escaped(find))"
        let (status, data) = try await send("GET", "/api/device/work-options?host=\(escaped(host))\(search)", authorized: true)
        if status == 403 { throw DashboardError.notAllowed }
        try check(status, data)
        return try decode(WorkOptions.self, data)
    }

    /// `POST /api/device/work`: start new work. 501 means the dashboard
    /// does not allow starting work.
    func startWork(_ request: StartWorkRequest, retry: Bool = false) async throws -> StartedWork {
        let path = request.agent == nil ? "/api/device/work" : "/api/device/task-start"
        var body = request.bodyJSON
        if retry, request.agent != nil { body["retry"] = true }
        let (status, data) = try await send("POST", path, body: body, authorized: true)
        switch status {
        case 403: throw DashboardError.notAllowed
        case 501: throw DashboardError.workStartOff
        default: try check(status, data)
        }
        return try decode(StartedWork.self, data)
    }

    func taskPreview(_ request: StartWorkRequest) async throws -> TaskPreview {
        guard let body = request.taskJSON else { throw DashboardError.notAllowed }
        let (status, data) = try await send("POST", "/api/device/task-preview", body: body, authorized: true)
        if status == 403 { throw DashboardError.notAllowed }
        try check(status, data)
        return try decode(TaskPreview.self, data)
    }

    private static func segment(_ id: String) -> String {
        id.addingPercentEncoding(withAllowedCharacters: .alphanumerics.union(CharacterSet(charactersIn: "-_.~"))) ?? id
    }
}

/// What a reported result changed (`GET …/reviews/{id}/evidence`,
/// review_evidence.rs): the diff from the task's start to its result, or
/// why it cannot be read. Read field by field: a field this app cannot
/// read falls back, and an unknown reason is still shown by its message.
struct ReviewEvidence: Decodable, Hashable, Sendable {
    struct Summary: Hashable, Sendable {
        var files = 0
        var added = 0
        var deleted = 0
        var binary = 0
    }

    struct File: Decodable, Hashable, Sendable {
        let path: String
        let oldPath: String?
        let status: String
        let added: Int?
        let deleted: Int?

        enum CodingKeys: String, CodingKey {
            case path, status, added, deleted
            case oldPath = "old_path"
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            path = try values.decode(String.self, forKey: .path)
            oldPath = ((try? values.decodeIfPresent(String.self, forKey: .oldPath)) ?? nil)?.nonEmpty
            status = ((try? values.decodeIfPresent(String.self, forKey: .status)) ?? nil) ?? ""
            added = (try? values.decodeIfPresent(Int.self, forKey: .added)) ?? nil
            deleted = (try? values.decodeIfPresent(Int.self, forKey: .deleted)) ?? nil
        }

        /// The path, or "old → new" for a rename or copy.
        var name: String { oldPath.map { "\($0) → \(path)" } ?? path }

        /// "+A −D", when the host counted lines (not for a binary file).
        var counts: String? {
            guard added != nil || deleted != nil else { return nil }
            return "+\(added ?? 0) −\(deleted ?? 0)"
        }
    }

    let reviewID: String
    let host: String
    /// `available`, or anything else: then `message` says why not.
    let status: String
    let reason: String?
    let message: String?
    let baseRevision: String?
    let patchDigest: String?
    let revision: String?
    let checkoutName: String?
    let summary: Summary
    let files: [File]
    let filesOmitted: Int
    let privatePathsOmitted: Int
    let diff: String
    let truncated: Bool

    enum CodingKeys: String, CodingKey {
        case host, status, reason, message, revision, summary, files, diff, truncated
        case reviewID = "review_id"
        case patchDigest = "patch_digest"
        case baseRevision = "base_revision"
        case checkoutName = "checkout_name"
        case filesOmitted = "files_omitted"
        case privatePathsOmitted = "private_paths_omitted"
    }

    private enum SummaryKeys: String, CodingKey { case files, added, deleted, binary }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        func text(_ key: CodingKeys) -> String? { ((try? values.decodeIfPresent(String.self, forKey: key)) ?? nil)?.nonEmpty }
        func number(_ key: CodingKeys) -> Int { max(0, ((try? values.decodeIfPresent(Int.self, forKey: key)) ?? nil) ?? 0) }
        reviewID = text(.reviewID) ?? ""
        host = text(.host) ?? ""
        status = text(.status) ?? "unavailable"
        reason = text(.reason)
        message = text(.message)
        baseRevision = text(.baseRevision)
        patchDigest = text(.patchDigest)
        revision = text(.revision)
        checkoutName = text(.checkoutName)
        var summary = Summary()
        if let counts = try? values.nestedContainer(keyedBy: SummaryKeys.self, forKey: .summary) {
            func count(_ key: SummaryKeys) -> Int { max(0, ((try? counts.decodeIfPresent(Int.self, forKey: key)) ?? nil) ?? 0) }
            summary = Summary(files: count(.files), added: count(.added), deleted: count(.deleted), binary: count(.binary))
        }
        self.summary = summary
        files = ((try? values.decodeIfPresent([TendLenient<File>].self, forKey: .files)) ?? nil)?.compactMap(\.value) ?? []
        filesOmitted = number(.filesOmitted)
        privatePathsOmitted = number(.privatePathsOmitted)
        diff = ((try? values.decodeIfPresent(String.self, forKey: .diff)) ?? nil) ?? ""
        truncated = ((try? values.decodeIfPresent(Bool.self, forKey: .truncated)) ?? nil) ?? false
    }

    var available: Bool { status == "available" }

    /// Reasons a second read can fix: the source host was busy, slow, or
    /// out of reach.
    static let transientReasons: Set<String> = ["busy", "timed_out", "host_unreachable"]

    /// Not available, for a reason a second read can fix.
    var transient: Bool { !available && reason.map(Self.transientReasons.contains) == true }

    /// Why it cannot be shown, in the host's own words.
    var unavailableText: String { message ?? reason ?? "" }

    /// "N files · +A −D".
    var summaryText: String {
        String(localized: "\(summary.files) files · +\(summary.added) −\(summary.deleted)")
    }

    /// "N binary", when any file is binary.
    var binaryText: String? {
        summary.binary > 0 ? String(localized: "\(summary.binary) binary") : nil
    }

    /// The listed files' remainder, when the host cut the list.
    var filesOmittedText: String? {
        filesOmitted > 0 ? String(localized: "\(filesOmitted) more files not listed") : nil
    }

    /// The paths left out because they changed before the task started.
    var privatePathsText: String? {
        privatePathsOmitted > 0 ? String(localized: "\(privatePathsOmitted) paths changed before the task started are left out") : nil
    }

    /// "On <host> at <revision's first 12>".
    func sourceText(fallbackHost: String) -> String {
        let place = host.nonEmpty ?? fallbackHost
        if let patchDigest { return String(localized: "Filed patch \(String(patchDigest.prefix(12))) on \(place)") }
        return String(localized: "No bound patch") + " · " + String(localized: "On \(place) at \(String((revision ?? "").prefix(12)))")
    }
}
