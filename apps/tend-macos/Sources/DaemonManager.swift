import Darwin
import Foundation

struct IncompatibleTenddError: LocalizedError {
    let socketPath: String
    let detail: String

    var errorDescription: String? {
        String(localized: "An older tendd is already serving \(socketPath). \(detail)")
    }
}

struct DaemonSocketOwner: Equatable, Sendable {
    static let legacyLaunchAgentLabels = ["dev.open330.tendd"]

    struct LsofRecord: Equatable, Sendable {
        var pid: Int32?
        var command: String?
        var uid: uid_t?
    }

    let pid: Int32
    let executablePath: String

    /// How long `lsof` may take before the lookup gives up and kills it.
    static let lookupTimeout: TimeInterval = 2

    static func find(
        socketPath: String,
        timeout: TimeInterval = lookupTimeout
    ) async throws -> DaemonSocketOwner {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/sbin/lsof")
        process.arguments = ["-nP", "-Fpcu", "-a", "-U", socketPath]
        let lsof = TendBoundedSubprocess(process)
        return try await withTaskCancellationHandler {
            try await Task.detached(priority: .userInitiated) {
                try owner(socketPath: socketPath, lsof: lsof, timeout: timeout)
            }.value
        } onCancel: {
            lsof.cancel()
        }
    }

    private static func owner(
        socketPath: String,
        lsof: TendBoundedSubprocess,
        timeout: TimeInterval
    ) throws -> DaemonSocketOwner {
        let attributes = try FileManager.default.attributesOfItem(atPath: socketPath)
        let socketOwner = (attributes[.ownerAccountID] as? NSNumber)?.uint32Value
        guard socketOwner == getuid() else {
            throw TendIPCError.server("refusing to replace a socket not owned by this user")
        }

        let data = try lsof.run(timeout: timeout)
        let records = parseLsof(String(decoding: data, as: UTF8.self))
        let candidates = records.compactMap { record -> Int32? in
            guard record.command == "tendd", record.uid == getuid() else { return nil }
            return record.pid
        }
        guard candidates.count == 1, let pid = candidates.first else {
            throw TendIPCError.server(
                "could not identify exactly one owner-only tendd for \(socketPath)"
            )
        }

        var pathBuffer = [CChar](repeating: 0, count: 4096)
        let pathLength = proc_pidpath(pid, &pathBuffer, UInt32(pathBuffer.count))
        guard pathLength > 0 else {
            throw TendIPCError.posix(operation: "proc_pidpath", code: errno)
        }
        let executablePath = String(
            decoding: pathBuffer.prefix(while: { $0 != 0 }).map { UInt8(bitPattern: $0) },
            as: UTF8.self
        )
        guard URL(fileURLWithPath: executablePath).lastPathComponent == "tendd" else {
            throw TendIPCError.server("the socket owner is not a tendd executable")
        }
        return DaemonSocketOwner(pid: pid, executablePath: executablePath)
    }

    static func parseLsof(_ output: String) -> [LsofRecord] {
        var records: [LsofRecord] = []
        var current: LsofRecord?
        for line in output.split(separator: "\n") {
            guard let field = line.first else { continue }
            let value = String(line.dropFirst())
            if field == "p" {
                if let current { records.append(current) }
                current = LsofRecord(pid: Int32(value), command: nil, uid: nil)
            } else if field == "c" {
                current?.command = value
            } else if field == "u" {
                current?.uid = uid_t(value)
            }
        }
        if let current { records.append(current) }
        return records
    }

    var homebrewExecutable: String? {
        guard let candidate = Self.homebrewExecutablePath(for: executablePath) else {
            return nil
        }
        return FileManager.default.isExecutableFile(atPath: candidate) ? candidate : nil
    }

    static func homebrewExecutablePath(for daemonPath: String) -> String? {
        if daemonPath.hasPrefix("/opt/homebrew/") {
            return "/opt/homebrew/bin/brew"
        } else if daemonPath.hasPrefix("/usr/local/") {
            return "/usr/local/bin/brew"
        } else {
            return nil
        }
    }

    func stop() async throws {
        // A launchd-managed cargo install is just as persistent as a Homebrew
        // one. Unload known legacy labels before stopping either executable,
        // otherwise KeepAlive can win the socket race against the bundled
        // daemon and leave the app in a restart loop.
        try await Self.bootOutLegacyLaunchAgents()
        if let brew = homebrewExecutable {
            try await Self.stopHomebrewService(brew: brew)
        }
        // Signal the pid even after a Homebrew stop: `brew services stop`
        // exits 0 with only a "not started" warning when this tendd was run
        // by hand (`tendd --socket …` from a shell) rather than as the
        // service, and leaves the process holding the socket.
        if Darwin.kill(pid, SIGTERM) != 0, errno != ESRCH {
            // ESRCH means the service stop or the bootout above already
            // reaped the daemon, which is the state this call is asking for.
            throw TendIPCError.posix(operation: "kill", code: errno)
        }

        for _ in 0..<100 {
            if Darwin.kill(pid, 0) != 0, errno == ESRCH { return }
            try await Task.sleep(for: .milliseconds(50))
        }
        throw TendIPCError.server("the existing tendd did not stop within five seconds")
    }

    private static func stopHomebrewService(brew: String) async throws {
        try await Task.detached(priority: .userInitiated) {
            let result = try TendCLIProcess.run(
                executable: URL(fileURLWithPath: brew),
                arguments: ["services", "stop", "open330/tap/tend"]
            )
            guard result.terminationStatus == 0 else {
                let data = result.standardError
                let detail = String(decoding: data, as: UTF8.self)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                throw TendIPCError.server(
                    detail.isEmpty ? "Homebrew could not stop the tend service" : detail
                )
            }
        }.value
    }

    /// Unload the legacy `LaunchAgent` for the rest of this login session, so
    /// its `KeepAlive` cannot resurrect the old daemon while the app brings up
    /// the bundled one.
    ///
    /// Deliberately `bootout` and never `launchctl disable`: `disable` writes a
    /// persistent override into
    /// `/var/db/com.apple.xpc.launchd/disabled.<uid>.plist` that survives the
    /// reboot and outranks the plist's own `RunAtLoad`, so one "replace the
    /// running daemon" would leave tendd silently absent at every later login
    /// — and `tend init` re-bootstraps a label launchd still refuses to run.
    /// `bootout` is scoped to the current session, which is the only window
    /// this race is fought in.
    private static func bootOutLegacyLaunchAgents() async throws {
        try await Task.detached(priority: .userInitiated) {
            let domain = "gui/\(getuid())"
            for label in legacyLaunchAgentLabels {
                let bootout = Process()
                bootout.executableURL = URL(fileURLWithPath: "/bin/launchctl")
                bootout.arguments = ["bootout", "\(domain)/\(label)"]
                bootout.standardOutput = FileHandle.nullDevice
                bootout.standardError = FileHandle.nullDevice
                try bootout.run()
                bootout.waitUntilExit()
                // A non-zero exit means the label was not loaded to begin
                // with, which is already the state this call wants.
            }
        }.value
    }
}

/// One subprocess run with a deadline. On timeout or cancellation the child's
/// process group gets SIGTERM, then SIGKILL after a short grace, and `run`
/// returns only once the child has been reaped (or the reap timeout passed)
/// and the stdout reader has stopped — a child that ignores SIGTERM can hold
/// neither the caller nor a reader thread.
final class TendBoundedSubprocess: @unchecked Sendable {
    struct TimedOut: LocalizedError {
        let timeout: TimeInterval
        var errorDescription: String? { "subprocess did not finish within \(timeout)s" }
    }

    /// How long a signalled child has to exit before SIGKILL.
    static let terminationGrace: TimeInterval = 0.3
    /// How long to wait for the reap after SIGKILL.
    static let reapTimeout: TimeInterval = 2

    private let lock = NSLock()
    private let process: Process
    /// Signalled on exit and on cancellation; waiters re-check the flags.
    private let wake = DispatchSemaphore(value: 0)
    private var cancelled = false
    private var exited = false
    private var output = Data()
    private var readerStopped = false

    init(_ process: Process) {
        self.process = process
    }

    /// Stops the child (if running) and makes `run` throw
    /// `CancellationError`; a later `run` refuses to start.
    func cancel() {
        lock.withLock { cancelled = true }
        wake.signal()
    }

    /// Whether the child has been reaped.
    var hasExited: Bool { lock.withLock { exited } }
    /// Whether the stdout reader has stopped for good.
    var readerFinished: Bool { lock.withLock { readerStopped } }
    /// The child's exit status; meaningful only after `run` returned.
    var terminationStatus: Int32 { process.terminationStatus }

    /// Runs the child to exit and returns its stdout. Blocks the calling
    /// thread for at most `timeout` plus the grace and reap bounds.
    func run(timeout: TimeInterval) throws -> Data {
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = FileHandle.nullDevice
        process.standardInput = FileHandle.nullDevice
        process.terminationHandler = { [self] _ in
            lock.withLock { exited = true }
            wake.signal()
        }
        try lock.withLock {
            if cancelled { throw CancellationError() }
            try process.run()
        }
        // Foundation starts the child as its own process-group leader, so
        // signalling the group also reaches anything it spawned.
        let pid = process.processIdentifier
        let ownsGroup = getpgid(pid) == pid
        let reader = startReading(pipe.fileHandleForReading)

        let deadline = DispatchTime.now() + timeout
        var failure: Error?
        while failure == nil, !hasExited {
            if lock.withLock({ cancelled }) {
                failure = CancellationError()
            } else if wake.wait(timeout: deadline) == .timedOut, !hasExited {
                failure = TimedOut(timeout: timeout)
            }
        }
        if let failure {
            stop(pid: pid, ownsGroup: ownsGroup)
            reader.finish()
            throw failure
        }
        // Exited: take what is buffered, but never wait on a straggler that
        // inherited the pipe.
        _ = reader.endOfFile.wait(timeout: .now() + 1)
        reader.finish()
        if lock.withLock({ cancelled }) { throw CancellationError() }
        return lock.withLock { output }
    }

    private func stop(pid: pid_t, ownsGroup: Bool) {
        func send(_ signal: Int32) {
            if ownsGroup {
                Darwin.kill(-pid, signal)
            } else if !hasExited {
                Darwin.kill(pid, signal)
            }
        }
        send(SIGTERM)
        let exitedGracefully = waitForExit(Self.terminationGrace)
        // Even after a graceful exit, a group member may be ignoring SIGTERM.
        if !exitedGracefully || ownsGroup { send(SIGKILL) }
        if !exitedGracefully { _ = waitForExit(Self.reapTimeout) }
    }

    private func waitForExit(_ timeout: TimeInterval) -> Bool {
        let deadline = DispatchTime.now() + timeout
        while !hasExited {
            if wake.wait(timeout: deadline) == .timedOut { return hasExited }
        }
        return true
    }

    private final class Reader: @unchecked Sendable {
        let source: DispatchSourceRead
        let handle: FileHandle
        let endOfFile = DispatchSemaphore(value: 0)
        let cancelled = DispatchSemaphore(value: 0)
        init(source: DispatchSourceRead, handle: FileHandle) {
            self.source = source
            self.handle = handle
        }
        /// Cancels the source, waits until no event handler can still be
        /// running, then closes the descriptor.
        func finish() {
            source.cancel()
            cancelled.wait()
            try? handle.close()
        }
    }

    /// Reads without ever blocking: a dispatch source fires only when data
    /// or end-of-file is ready, so stopping it never waits on the child.
    private func startReading(_ handle: FileHandle) -> Reader {
        let descriptor = handle.fileDescriptor
        let source = DispatchSource.makeReadSource(
            fileDescriptor: descriptor,
            queue: DispatchQueue(label: "dev.tend.mac.bounded-subprocess", qos: .userInitiated)
        )
        let reader = Reader(source: source, handle: handle)
        source.setEventHandler { [self, weak source] in
            var buffer = [UInt8](repeating: 0, count: 16_384)
            let count = Darwin.read(descriptor, &buffer, buffer.count)
            if count > 0 {
                lock.withLock { output.append(contentsOf: buffer[0..<count]) }
            } else if count == 0 || (errno != EAGAIN && errno != EINTR) {
                reader.endOfFile.signal()
                source?.cancel()
            }
        }
        source.setCancelHandler { [self] in
            lock.withLock { readerStopped = true }
            reader.cancelled.signal()
        }
        source.resume()
        return reader
    }
}

/// Runs `/bin/launchctl` and reports its exit status. Injectable so the
/// owner decision can be tested without touching the real launchd domain.
struct TendLaunchctl: Sendable {
    var run: @Sendable ([String]) async throws -> Int32

    /// How long one `launchctl` call may take before it is killed.
    static let timeout: TimeInterval = 5

    static let system = TendLaunchctl { arguments in
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/launchctl")
        process.arguments = arguments
        let launchctl = TendBoundedSubprocess(process)
        return try await withTaskCancellationHandler {
            try await Task.detached(priority: .userInitiated) {
                _ = try launchctl.run(timeout: timeout)
                return launchctl.terminationStatus
            }.value
        } onCancel: {
            launchctl.cancel()
        }
    }
}

/// Who starts tendd on this Mac. A loaded LaunchAgent (`tend init`'s
/// `dev.open330.tendd`, or the Homebrew service) has `KeepAlive`: if the app
/// spawned its own tendd as well, launchd's copy would be refused the socket
/// and respawned every throttle interval, and the two would race after every
/// upgrade. So when such a job is loaded it is the one owner, and the app
/// only asks launchd to start or restart it.
enum TenddOwner: Equatable, Sendable {
    /// No LaunchAgent serves the app's socket: the app runs tendd itself.
    case app
    /// This loaded launchd job owns tendd.
    case launchAgent(label: String)

    /// Labels of launchd jobs that run tendd on the daemon's default socket,
    /// in the order they are probed.
    static let launchAgentLabels = ["dev.open330.tendd", "homebrew.mxcl.tend"]

    /// The socket a LaunchAgent's tendd listens on: tendd's own default on
    /// macOS, since neither job sets `TEND_SOCKET`.
    static func launchAgentSocketPath(uid: uid_t = getuid()) -> String {
        "/tmp/tend-\(uid).sock"
    }

    static func launchdTarget(label: String, uid: uid_t = getuid()) -> String {
        "gui/\(uid)/\(label)"
    }

    /// The decision itself: a loaded job owns tendd only for the socket its
    /// tendd actually serves.
    static func decide(
        loadedLabel: String?,
        socketPath: String,
        uid: uid_t = getuid()
    ) -> TenddOwner {
        guard let loadedLabel, socketPath == launchAgentSocketPath(uid: uid) else {
            return .app
        }
        return .launchAgent(label: loadedLabel)
    }

    /// `launchctl print`'s exit status for a label launchd does not know.
    static let launchctlServiceNotFound: Int32 = 113

    /// The first job in `launchAgentLabels` that launchd has loaded in the
    /// user's GUI domain. Only a definite "no such service" counts as absent:
    /// a probe that fails any other way throws, because guessing "absent"
    /// would let the app spawn a second tendd beside a KeepAlive job — the
    /// very loop this owner check exists to prevent.
    static func loadedLaunchAgent(
        launchctl: TendLaunchctl,
        uid: uid_t = getuid()
    ) async throws -> String? {
        for label in launchAgentLabels {
            try Task.checkCancellation()
            let status: Int32
            do {
                status = try await launchctl.run(["print", launchdTarget(label: label, uid: uid)])
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                throw TenddLaunchdProbeError(label: label, detail: error.localizedDescription)
            }
            switch status {
            case 0:
                return label
            case launchctlServiceNotFound:
                continue
            default:
                throw TenddLaunchdProbeError(
                    label: label,
                    detail: String(localized: "launchctl print exited with status \(status).")
                )
            }
        }
        return nil
    }

    static func resolve(
        socketPath: String,
        launchctl: TendLaunchctl,
        uid: uid_t = getuid()
    ) async throws -> TenddOwner {
        // Skip the probe for a socket no LaunchAgent serves.
        guard socketPath == launchAgentSocketPath(uid: uid) else { return .app }
        let loaded = try await loadedLaunchAgent(launchctl: launchctl, uid: uid)
        return decide(loadedLabel: loaded, socketPath: socketPath, uid: uid)
    }
}

struct TenddLaunchAgentError: LocalizedError {
    let label: String
    let detail: String

    var errorDescription: String? {
        String(localized: "The LaunchAgent \(label) owns tendd on this Mac. \(detail)")
    }
}

/// launchd could not say whether a tendd LaunchAgent is loaded, so the app
/// neither spawns tendd nor assumes the job owns it.
struct TenddLaunchdProbeError: LocalizedError {
    let label: String
    let detail: String

    var errorDescription: String? {
        String(localized: "Could not tell whether the LaunchAgent \(label) runs tendd. \(detail)")
    }
}

@MainActor
final class DaemonManager {
    /// Starts tendd on a socket and returns a probe for whether it still runs.
    typealias Spawner = @MainActor (_ socketPath: String) throws -> @MainActor () -> Bool
    /// The pid serving a socket, or nil when it cannot be told. Names a
    /// tendd too old to send a boot id.
    typealias SocketOwnerPID = @Sendable (_ socketPath: String) async -> Int32?

    static let systemSocketOwnerPID: SocketOwnerPID = { socketPath in
        try? await DaemonSocketOwner.find(socketPath: socketPath).pid
    }

    private var launchedProcess: Process?
    /// False: only connect to a tendd that is already running, never start
    /// or replace one (the design capture's fixture daemon).
    let launchesDaemon: Bool
    private let launchctl: TendLaunchctl
    private let uid: uid_t
    private let spawner: Spawner?
    private let socketOwnerPID: SocketOwnerPID
    /// Readiness polling: attempts and the pause between them.
    private let readyAttempts: Int
    private let readyInterval: Duration

    init(
        launchesDaemon: Bool = true,
        launchctl: TendLaunchctl = .system,
        uid: uid_t = getuid(),
        readyAttempts: Int = 30,
        readyInterval: Duration = .milliseconds(100),
        socketOwnerPID: @escaping SocketOwnerPID = DaemonManager.systemSocketOwnerPID,
        spawner: Spawner? = nil
    ) {
        self.socketOwnerPID = socketOwnerPID
        self.launchesDaemon = launchesDaemon
        self.launchctl = launchctl
        self.uid = uid
        self.readyAttempts = readyAttempts
        self.readyInterval = readyInterval
        self.spawner = spawner
    }

    func ensureRunning(client: TendIPCClient) async throws {
        do {
            try await client.hello()
            return
        } catch let error as TendIPCError {
            switch error {
            case .server, .incompatibleProtocol:
                throw IncompatibleTenddError(
                    socketPath: client.socketPath,
                    detail: error.localizedDescription
                )
            case .posix(_, let code) where launchesDaemon && (code == ENOENT || code == ECONNREFUSED || code == ENOTSOCK):
                break
            default:
                throw error
            }
        }

        switch try await TenddOwner.resolve(socketPath: client.socketPath, launchctl: launchctl, uid: uid) {
        case .launchAgent(let label):
            try await startLaunchAgentOrReportIncompatible(label: label, restart: false, client: client)
        case .app:
            try await launchBundledDaemon(client: client)
        }
    }

    func replaceRunningDaemon(client: TendIPCClient) async throws {
        guard launchesDaemon else {
            throw TendIPCError.server("this window only connects to a running tendd")
        }
        let socketPath = client.socketPath
        if case .launchAgent(let label) = try await TenddOwner.resolve(
            socketPath: socketPath, launchctl: launchctl, uid: uid
        ) {
            // launchd owns tendd: restart its job instead of running a second
            // copy. That reloads config and picks up an upgraded binary. A job
            // that still runs a tendd this app cannot speak to stays in
            // charge; the person upgrades it rather than the app competing.
            try await startLaunchAgentOrReportIncompatible(label: label, restart: true, client: client)
            return
        }
        let owner = try await DaemonSocketOwner.find(socketPath: socketPath)
        try await owner.stop()
        try await launchBundledDaemon(client: client)
    }

    private func startLaunchAgentOrReportIncompatible(
        label: String,
        restart: Bool,
        client: TendIPCClient
    ) async throws {
        do {
            try await startLaunchAgent(label: label, restart: restart, client: client)
        } catch let error as TendIPCError {
            switch error {
            case .server, .incompatibleProtocol:
                throw IncompatibleTenddError(
                    socketPath: client.socketPath,
                    detail: String(
                        localized: "It is run by the LaunchAgent \(label); upgrade that install (tend upgrade, or brew upgrade tend for Homebrew), then reload. \(error.localizedDescription)"
                    )
                )
            default:
                throw error
            }
        }
    }

    /// Asks launchd to start (or with `restart`, kill and restart) its job,
    /// then waits for that tendd to answer. Never spawns a tendd of its own.
    private func startLaunchAgent(label: String, restart: Bool, client: TendIPCClient) async throws {
        // On a restart the answer must come from a new process: a tendd that
        // launchd does not control (one an older app spawned, say) would
        // keep the socket, and its `hello` would pass for the restarted job.
        let previous = restart ? await daemonIdentity(client: client) : nil
        TendLog.daemon.info("asking launchd to \(restart ? "restart" : "start", privacy: .public) \(label, privacy: .public)")
        var arguments = ["kickstart"]
        if restart { arguments.append("-k") }
        arguments.append(TenddOwner.launchdTarget(label: label, uid: uid))
        let status = try await launchctl.run(arguments)
        guard status == 0 else {
            throw TenddLaunchAgentError(
                label: label,
                detail: String(localized: "launchctl kickstart exited with status \(status).")
            )
        }
        do {
            // launchd may still be tearing the old process down after `-k`,
            // so the job gets a longer window than a spawned child.
            try await waitUntilReady(
                client: client,
                isRunning: nil,
                attempts: readyAttempts * 3,
                accept: { [self] hello in
                    guard let previous else { return true }
                    let current = await daemonIdentity(hello: hello, socketPath: client.socketPath)
                    // An identity that cannot be read is not proof of a stray.
                    return current == nil || current != previous
                }
            )
        } catch is TenddDidNotRestart {
            throw TenddLaunchAgentError(
                label: label,
                detail: String(
                    localized: "The tendd on the socket did not restart: another tendd that launchd does not manage is holding it. Quit that tendd, then reload."
                )
            )
        } catch let error as TendIPCError {
            switch error {
            case .server, .incompatibleProtocol:
                throw error
            default:
                throw TenddLaunchAgentError(label: label, detail: error.localizedDescription)
            }
        }
    }

    private func launchBundledDaemon(client: TendIPCClient) async throws {
        let spawn = spawner ?? { [weak self] socketPath in
            guard let self else { throw CancellationError() }
            let process = try self.spawnProcess(socketPath: socketPath)
            return { process.isRunning }
        }
        let isRunning = try spawn(client.socketPath)
        try await waitUntilReady(client: client, isRunning: isRunning, attempts: readyAttempts)
    }

    private func spawnProcess(socketPath: String) throws -> Process {
        let process = Process()
        if let bundled = bundledDaemonURL() {
            TendLog.daemon.info("starting bundled tendd")
            process.executableURL = bundled
            process.arguments = ["--socket", socketPath]
        } else {
            TendLog.daemon.info("starting tendd from PATH")
            process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            process.arguments = ["tendd", "--socket", socketPath]
        }
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        // A GUI launch does not inherit the user's interactive-shell PATH.
        // Credentials are passed only to an individual Ask child over the
        // owner-only IPC socket, never installed daemon-wide.
        process.environment = TendProviderCredentialStore.augmentPath(
            ProcessInfo.processInfo.environment
        )
        try process.run()
        launchedProcess = process
        return process
    }

    /// Polls `hello` until tendd answers. `isRunning` lets a spawned child
    /// that already exited end the wait early.
    private struct TenddDidNotRestart: Error {}

    /// Which process answers on the socket: the boot id, or for a tendd too
    /// old to send one, the socket owner's pid. Nil when neither is known.
    private func daemonIdentity(client: TendIPCClient) async -> String? {
        guard let hello = try? await client.hello() else { return nil }
        return await daemonIdentity(hello: hello, socketPath: client.socketPath)
    }

    private func daemonIdentity(hello: TendDaemonHello, socketPath: String) async -> String? {
        if let bootID = hello.bootID { return "boot:\(bootID)" }
        return await socketOwnerPID(socketPath).map { "pid:\($0)" }
    }

    /// Polls `hello` until tendd answers and `accept` takes the answer.
    private func waitUntilReady(
        client: TendIPCClient,
        isRunning: (@MainActor () -> Bool)?,
        attempts: Int,
        accept: (TendDaemonHello) async -> Bool = { _ in true }
    ) async throws {
        var lastError: Error?
        for attempt in 0..<attempts {
            do {
                let hello = try await client.hello()
                guard await accept(hello) else { throw TenddDidNotRestart() }
                TendLog.daemon.info("tendd is ready")
                return
            } catch {
                lastError = error
                if let isRunning, !isRunning(), attempt > 2 { break }
                try await Task.sleep(for: readyInterval)
            }
        }
        TendLog.daemon.error(
            "tendd did not become ready: \((lastError?.localizedDescription ?? "unknown error"), privacy: .public)"
        )
        throw lastError ?? TendIPCError.server("tendd did not become ready")
    }

    private func bundledDaemonURL() -> URL? {
        let url = Bundle.main.bundleURL
            .appendingPathComponent("Contents", isDirectory: true)
            .appendingPathComponent("Helpers", isDirectory: true)
            .appendingPathComponent("tendd")
        return FileManager.default.isExecutableFile(atPath: url.path) ? url : nil
    }
}
