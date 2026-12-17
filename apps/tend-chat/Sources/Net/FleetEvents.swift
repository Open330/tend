// GET /api/device/events: the dashboard says "the fleet changed" and the
// chat fetches GET /api/device/fleet right away, instead of waiting for the
// next poll (docs/DASHBOARD.md § Paired devices, live fleet signal). The
// stream carries no fleet data; the poll stays as a slow fallback.
import Foundation

/// One server-sent event.
struct SSEEvent: Equatable, Sendable {
    var name: String
    var data: String
}

/// Server-sent events, as bytes arrive (the WHATWG event stream format):
/// lines end in LF, CRLF or CR; a blank line ends an event; `:` lines are
/// comments (heartbeats); `id:` and `retry:` are not needed here.
struct SSEParser: Sendable {
    /// Longest line kept; the dashboard's lines are a few bytes.
    static let maxLine = 16 * 1024
    /// Most data one event may gather; a larger event is dropped whole.
    static let maxEvent = 16 * 1024

    private var line: [UInt8] = []
    private var lastWasCR = false
    private var name = ""
    private var data: [String] = []
    private var dataBytes = 0
    private var hasData = false
    private var overlong = false
    private var eventOverlong = false

    /// Bytes held for the line and the event not yet ended.
    var buffered: Int { line.count + dataBytes }

    /// The events completed by these bytes, in order.
    mutating func feed(_ bytes: some Sequence<UInt8>) -> [SSEEvent] {
        var events: [SSEEvent] = []
        for byte in bytes {
            switch byte {
            case UInt8(ascii: "\n") where lastWasCR:
                lastWasCR = false
            case UInt8(ascii: "\n"), UInt8(ascii: "\r"):
                lastWasCR = byte == UInt8(ascii: "\r")
                if let event = endLine() { events.append(event) }
            default:
                lastWasCR = false
                if line.count < Self.maxLine { line.append(byte) } else { overlong = true }
            }
        }
        return events
    }

    private mutating func endLine() -> SSEEvent? {
        defer { line.removeAll(keepingCapacity: true); overlong = false }
        if line.isEmpty {
            defer { name = ""; data = []; dataBytes = 0; hasData = false; eventOverlong = false }
            guard hasData, !eventOverlong else { return nil }
            return SSEEvent(name: name.isEmpty ? "message" : name, data: data.joined(separator: "\n"))
        }
        // A cut line is not trusted for anything, and spoils its event.
        if overlong {
            eventOverlong = true
            data = []
            dataBytes = 0
            return nil
        }
        if line.first == UInt8(ascii: ":") { return nil }
        let text = String(decoding: line, as: UTF8.self)
        let field: Substring
        var value: Substring
        if let colon = text.firstIndex(of: ":") {
            field = text[..<colon]
            value = text[text.index(after: colon)...]
            if value.first == " " { value = value.dropFirst() }
        } else {
            field = Substring(text)
            value = ""
        }
        switch field {
        case "event": name = String(value)
        case "data":
            hasData = true
            // Each line also costs its separator.
            dataBytes += value.utf8.count + 1
            if dataBytes > Self.maxEvent {
                eventOverlong = true
                data = []
                dataBytes = 0
            } else if !eventOverlong {
                data.append(String(value))
            }
        default: break
        }
        return nil
    }
}

/// Bytes as they arrive, handed to the parser a line (or at most
/// `chunkLimit` bytes) at a time: nothing gathers without bound however the
/// stream is cut.
struct SSEReader: Sendable {
    static let chunkLimit = 1024

    private var chunk: [UInt8] = []
    private var parser = SSEParser()

    /// Bytes held: the chunk not yet parsed and what the parser keeps.
    var buffered: Int { chunk.count + parser.buffered }

    mutating func receive(_ byte: UInt8) -> [SSEEvent] {
        chunk.append(byte)
        guard byte == UInt8(ascii: "\n") || byte == UInt8(ascii: "\r") || chunk.count >= Self.chunkLimit else { return [] }
        defer { chunk.removeAll(keepingCapacity: true) }
        return parser.feed(chunk)
    }

    /// Reads `bytes` to their end, calling `onEvent` for each event.
    static func read<Bytes: AsyncSequence>(_ bytes: Bytes, onEvent: @MainActor @Sendable (SSEEvent) -> Void) async throws where Bytes.Element == UInt8 {
        var reader = SSEReader()
        for try await byte in bytes {
            for event in reader.receive(byte) { await onEvent(event) }
        }
    }
}

/// How the live fleet signal stands for the chat's dashboard, and the
/// poller's timing decisions (pure, for tests).
enum FleetLink: Equatable, Sendable {
    /// Not open (the dashboard does not list `fleet_events`, or the app is
    /// in the background).
    case off
    case live
    /// Dropped; `failures` in a row since it was last live.
    case down(failures: Int)
    /// The dashboard answered 404: an older tend. Polling only.
    case unsupported

    /// Seconds between fallback polls while the signal is live.
    static let livePoll: Double = 30
    /// The failure count after a stream ended without an error: a reset
    /// only when Tend had said `ready` and the stream stayed open a minute
    /// after it (`readyFor`: nil when it never said it).
    static func cleanEndFailures(previous: Int, readyFor: Duration?) -> Int {
        if let readyFor, readyFor >= .seconds(60) { return 0 }
        return previous + 1
    }

    /// Shortest time from one fetch's start to the next.
    static let minGap: Double = 1.5

    /// How often to poll: slowly while the signal is live (it tells us
    /// sooner), else as set (see `ChatStore.pollEvery`). A signal says the
    /// fleet changed, not what changed: a fetch that failed while live is
    /// tried again after 2, 4, 8, 16 then 30 s (`failedFetches` in a row),
    /// not left until the next signal or the 30 s poll.
    func pollEvery(_ seconds: Double, seen: Bool, failedFetches: Int = 0) -> Double {
        guard self == .live else { return ChatStore.pollEvery(seconds, seen: seen) }
        let every = max(seconds, Self.livePoll)
        guard failedFetches > 0 else { return every }
        return min(every, Self.fetchRetry(failures: failedFetches))
    }

    /// Seconds before fetching again after `failures` failed fetches in a
    /// row while the signal is live: 2, 4, 8, 16, then the live poll.
    static func fetchRetry(failures: Int) -> Double {
        min(livePoll, pow(2, Double(min(max(failures, 1), 5))))
    }

    /// A failed fetch worth trying again soon while live: the network or a
    /// passing server fault (transport, 408, 5xx). Rate limits (429),
    /// permissions, other 4xx, a turned-off feature (501) and answers that
    /// do not decode would only fail again faster: they keep the usual poll.
    static func retriesSoon(_ error: any Error) -> Bool {
        switch error as? ChatError {
        case .transport?: return true
        case .server(let status, _)?: return status == 408 || ((500...599).contains(status) && status != 501)
        default: return false
        }
    }

    /// The link once the app leaves the front (iOS) or no window is seen
    /// (macOS) and the stream is closed: a live signal is down with no
    /// failure (nothing went wrong, so coming back opens it at once);
    /// a backoff under way, an older tend or no stream stay as they are.
    var leavingScreen: FleetLink {
        self == .live ? .down(failures: 0) : self
    }

    /// Seconds the poller still waits after a fetch that started at
    /// `fetchStarted` before it takes the next wake.
    /// Times are on the monotonic clock: a wall-clock correction neither
    /// shortens the gap nor holds back the fallback poll.
    static func gapLeft(after fetchStarted: ContinuousClock.Instant, now: ContinuousClock.Instant, gap: Double = minGap) -> Double {
        max(0, gap - seconds(now - fetchStarted))
    }

    /// The poll timer is due: no fetch has started for `every` seconds.
    static func pollDue(lastFetch: ContinuousClock.Instant?, now: ContinuousClock.Instant, every: Double) -> Bool {
        guard let lastFetch else { return true }
        return seconds(now - lastFetch) >= every
    }

    static func seconds(_ duration: Duration) -> Double {
        Double(duration.components.seconds) + Double(duration.components.attoseconds) / 1e18
    }

    /// Seconds to wait before opening the stream again: soon after a stream
    /// the server ended (its lifetime), then 1, 2, 4 … 30 after failures.
    static func reconnectDelay(failures: Int) -> Double {
        guard failures > 0 else { return 0.5 }
        return min(30, pow(2, Double(min(failures, 6) - 1)))
    }
}

/// How long the poller waits after a fetch before the next one. While the
/// live signal is open, signals that keep coming without anything new (a
/// dashboard that signals every small change) would have it fetch every
/// 1.5 s for nothing; each such fetch stretches the wait after it (1.5,
/// 2.5, then 3 s: about half the fetches, an answer shown about 1.5 s
/// later; measured against such a dashboard, PERFORMANCE.md). A fetch that found
/// something steps it back one at once (a run of real changes is soon at
/// 1.5 s again), and a wake after a quiet spell brings it straight back.
/// Without the live signal (polling, or in the background) it stays 1.5 s.
struct FleetPacer: Equatable, Sendable {
    static let gaps: [Double] = [FleetLink.minGap, 2.5, 3]
    /// A wake this long after the last wait ended is not part of a stream.
    static let quiet: Double = 2

    private(set) var streak = 0

    /// The wait after a fetch, decided once it is done: it was woken
    /// `waited` seconds after the last wait ended, and `changed` something
    /// shown or not.
    mutating func gap(waited: Double, changed: Bool, live: Bool) -> Double {
        if !live || waited >= Self.quiet {
            streak = 0
        } else if changed {
            streak = max(streak - 1, 0)
        } else {
            streak = min(streak + 1, Self.gaps.count - 1)
        }
        return Self.gaps[streak]
    }
}

extension ChatClient {
    enum StreamEnd: Error, Equatable {
        /// The dashboard has no /api/device/events (an older tend).
        case unsupported
    }

    /// No overall limit on a stream; a silent one fails after 40 s (the
    /// dashboard sends a heartbeat every 15 s).
    private static let streamSession: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.httpShouldSetCookies = false
        configuration.urlCache = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = 40
        configuration.timeoutIntervalForResource = 24 * 3600
        return URLSession(configuration: configuration, delegate: NoRedirectsForStream(), delegateQueue: nil)
    }()

    /// Reads GET /api/device/events until the server ends it (returns) or it
    /// fails (throws), calling `onEvent` for each event.
    func watchFleet(onEvent: @MainActor @Sendable (SSEEvent) -> Void) async throws {
        guard let token else { throw ChatError.signedOut }
        var request = URLRequest(url: origin.appending(path: "/api/device/events"))
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        request.setValue("tend-chat", forHTTPHeaderField: "X-Tend-Via")
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        let bytes: URLSession.AsyncBytes
        let response: URLResponse
        do {
            (bytes, response) = try await Self.streamSession.bytes(for: request)
        } catch let error as URLError where error.code == .cancelled {
            throw CancellationError()
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw ChatError.transport(error.localizedDescription)
        }
        guard let http = response as? HTTPURLResponse else { throw ChatError.transport("no HTTP response") }
        switch http.statusCode {
        case 200:
            break
        case 401: throw ChatError.signedOut
        case 403: throw ChatError.notAllowed
        case 404, 405: throw StreamEnd.unsupported
        default: throw ChatError.server(http.statusCode, HTTPURLResponse.localizedString(forStatusCode: http.statusCode))
        }
        guard http.value(forHTTPHeaderField: "Content-Type")?.hasPrefix("text/event-stream") == true else {
            throw StreamEnd.unsupported
        }
        do {
            try await SSEReader.read(bytes, onEvent: onEvent)
        } catch let error as URLError where error.code == .cancelled {
            throw CancellationError()
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw ChatError.transport(error.localizedDescription)
        }
    }
}

private final class NoRedirectsForStream: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest) async -> URLRequest? {
        nil
    }
}
