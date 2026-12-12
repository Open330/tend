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

    private var line: [UInt8] = []
    private var lastWasCR = false
    private var name = ""
    private var data: [String] = []
    private var hasData = false
    private var overlong = false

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
            defer { name = ""; data = []; hasData = false }
            guard hasData else { return nil }
            return SSEEvent(name: name.isEmpty ? "message" : name, data: data.joined(separator: "\n"))
        }
        // A cut line is not trusted for anything.
        if overlong || line.first == UInt8(ascii: ":") { return nil }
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
        case "data": data.append(String(value)); hasData = true
        default: break
        }
        return nil
    }
}

/// How the live fleet signal stands for the chat's dashboard.
enum FleetLink: Equatable, Sendable {
    /// Not open yet, or the dashboard does not list `fleet_events`.
    case off
    case live
    /// Dropped; `failures` in a row since it was last live.
    case down(failures: Int)
    /// The dashboard answered 404: an older tend. Polling only.
    case unsupported

    /// Seconds between fallback polls while the signal is live.
    static let livePoll: Double = 30
    /// Shortest gap between two fleet fetches a signal asks for.
    static let fetchGap: Double = 0.5

    /// How often to poll: slowly while the signal is live (it tells us
    /// sooner), else as set (see `ChatStore.pollEvery`).
    func pollEvery(_ seconds: Double, seen: Bool) -> Double {
        self == .live ? max(seconds, Self.livePoll) : ChatStore.pollEvery(seconds, seen: seen)
    }

    /// Seconds to wait before opening the stream again: soon after a stream
    /// the server ended (its lifetime), then 1, 2, 4 … 30 after failures.
    static func reconnectDelay(failures: Int) -> Double {
        guard failures > 0 else { return 0.5 }
        return min(30, pow(2, Double(min(failures, 6) - 1)))
    }

    /// Seconds until a signal's fetch may start, so fetches stay at least
    /// `fetchGap` apart.
    static func fetchDelay(lastFetch: Date?, now: Date) -> Double {
        guard let lastFetch else { return 0 }
        return max(0, fetchGap - now.timeIntervalSince(lastFetch))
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
        var parser = SSEParser()
        var chunk: [UInt8] = []
        chunk.reserveCapacity(256)
        do {
            for try await byte in bytes {
                chunk.append(byte)
                // Hand over whole lines: events end in a newline.
                guard byte == UInt8(ascii: "\n") || byte == UInt8(ascii: "\r") else { continue }
                for event in parser.feed(chunk) { await onEvent(event) }
                chunk.removeAll(keepingCapacity: true)
            }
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
