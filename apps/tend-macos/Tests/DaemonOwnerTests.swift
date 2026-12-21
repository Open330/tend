import Darwin
import Foundation
import Testing
@testable import Tend

/// Records every `launchctl` call and answers `print` for the loaded labels.
private final class LaunchctlProbe: @unchecked Sendable {
    private let lock = NSLock()
    private let loaded: Set<String>
    private let kickstartStatus: Int32
    private let printFailure: Int32?
    private var calls: [[String]] = []

    init(loaded: Set<String> = [], kickstartStatus: Int32 = 0, printFailure: Int32? = nil) {
        self.loaded = loaded
        self.kickstartStatus = kickstartStatus
        self.printFailure = printFailure
    }

    var recorded: [[String]] { lock.withLock { calls } }
    var kickstarts: [[String]] { recorded.filter { $0.first == "kickstart" } }

    var launchctl: TendLaunchctl {
        TendLaunchctl { [self] arguments in
            lock.withLock { calls.append(arguments) }
            switch arguments.first {
            case "print":
                let label = arguments.last?.split(separator: "/").last.map(String.init) ?? ""
                if let printFailure { return printFailure }
                return loaded.contains(label) ? 0 : TenddOwner.launchctlServiceNotFound
            case "kickstart":
                return kickstartStatus
            default:
                return 1
            }
        }
    }
}

/// A daemon socket: refuses connections until `bringUp`, then answers hello.
private final class SocketProbe: @unchecked Sendable {
    private let lock = NSLock()
    private var up = false
    private var helloAnswer: [String: Any] = [:]

    func bringUp(minProtocol: Int = 1, maxProtocol: Int = 6, bootID: String? = "boot-1") {
        lock.withLock {
            up = true
            helloAnswer = [
                "ok": true,
                "boot_id": bootID ?? "",
                "min_protocol": minProtocol,
                "max_protocol": maxProtocol,
                "capabilities": [
                    TendIPCClient.byteSafeCapability,
                    TendIPCClient.attachmentIdentityCapability,
                    TendIPCClient.workControlCapability,
                ],
            ]
        }
    }

    func request(path _: String, payload _: Data) throws -> Data {
        let answer: [String: Any]? = lock.withLock { up ? helloAnswer : nil }
        guard let answer else {
            throw TendIPCError.posix(operation: "connect", code: ECONNREFUSED)
        }
        return try JSONSerialization.data(withJSONObject: answer)
    }
}

private let testUID: uid_t = 501
private let agentSocket = TenddOwner.launchAgentSocketPath(uid: testUID)

@Test func ownerDecisionPrefersALoadedLaunchAgentOnlyForItsSocket() {
    #expect(
        TenddOwner.decide(loadedLabel: "dev.open330.tendd", socketPath: agentSocket, uid: testUID)
            == .launchAgent(label: "dev.open330.tendd")
    )
    #expect(TenddOwner.decide(loadedLabel: nil, socketPath: agentSocket, uid: testUID) == .app)
    // A custom TEND_SOCKET is not what the LaunchAgent's tendd serves.
    #expect(
        TenddOwner.decide(loadedLabel: "dev.open330.tendd", socketPath: "/tmp/other.sock", uid: testUID)
            == .app
    )
    #expect(TenddOwner.launchAgentLabels.contains("dev.open330.tendd"))
    #expect(TenddOwner.launchAgentLabels.contains("homebrew.mxcl.tend"))
}

@Test func resolveProbesLaunchdOnlyForTheDefaultSocket() async throws {
    let probe = LaunchctlProbe(loaded: ["homebrew.mxcl.tend"])
    let owner = try await TenddOwner.resolve(socketPath: agentSocket, launchctl: probe.launchctl, uid: testUID)
    #expect(owner == .launchAgent(label: "homebrew.mxcl.tend"))
    #expect(probe.recorded.first == ["print", "gui/501/dev.open330.tendd"])

    let other = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    #expect(try await TenddOwner.resolve(socketPath: "/tmp/x.sock", launchctl: other.launchctl, uid: testUID) == .app)
    #expect(other.recorded.isEmpty)
}

@MainActor
@Test func loadedLaunchAgentIsKickstartedAndTheAppNeverSpawns() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    var spawned: [String] = []
    let manager = DaemonManager(
        launchctl: TendLaunchctl { arguments in
            let status = try await launchctl.launchctl.run(arguments)
            if arguments.first == "kickstart" { socket.bringUp() }
            return status
        },
        uid: testUID,
        readyAttempts: 5,
        readyInterval: .milliseconds(1),
        spawner: { path in
            spawned.append(path)
            return { true }
        }
    )
    let client = TendIPCClient(socketPath: agentSocket, request: socket.request)

    try await manager.ensureRunning(client: client)

    #expect(spawned.isEmpty)
    #expect(launchctl.kickstarts == [["kickstart", "gui/501/dev.open330.tendd"]])
}

@MainActor
@Test func withoutALaunchAgentTheAppSpawnsTendd() async throws {
    let launchctl = LaunchctlProbe()
    let socket = SocketProbe()
    var spawned: [String] = []
    let manager = DaemonManager(
        launchctl: launchctl.launchctl,
        uid: testUID,
        readyAttempts: 5,
        readyInterval: .milliseconds(1),
        spawner: { path in
            spawned.append(path)
            socket.bringUp()
            return { true }
        }
    )
    let client = TendIPCClient(socketPath: agentSocket, request: socket.request)

    try await manager.ensureRunning(client: client)

    #expect(spawned == [agentSocket])
    #expect(launchctl.kickstarts.isEmpty)
}

@MainActor
@Test func aRunningDaemonNeedsNeitherLaunchdNorASpawn() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    socket.bringUp()
    var spawned = 0
    let manager = DaemonManager(
        launchctl: launchctl.launchctl,
        uid: testUID,
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    try await manager.ensureRunning(client: TendIPCClient(socketPath: agentSocket, request: socket.request))

    #expect(spawned == 0)
    #expect(launchctl.recorded.isEmpty)
}

@MainActor
@Test func aLaunchAgentThatNeverComesUpFailsWithoutSpawning() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    var spawned = 0
    let manager = DaemonManager(
        launchctl: launchctl.launchctl,
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    await #expect(throws: TenddLaunchAgentError.self) {
        try await manager.ensureRunning(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    }
    #expect(spawned == 0)
    #expect(launchctl.kickstarts.count == 1)
}

@MainActor
@Test func anIncompatibleLaunchAgentDaemonAsksForTheExplicitReplacement() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    var spawned = 0
    let manager = DaemonManager(
        launchctl: TendLaunchctl { arguments in
            let status = try await launchctl.launchctl.run(arguments)
            if arguments.first == "kickstart" { socket.bringUp(minProtocol: 1, maxProtocol: 2) }
            return status
        },
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    await #expect(throws: IncompatibleTenddError.self) {
        try await manager.ensureRunning(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    }
    #expect(spawned == 0)
}

@MainActor
@Test func reloadRestartsTheLaunchAgentInsteadOfSpawning() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    socket.bringUp(bootID: "before")
    var spawned = 0
    let manager = DaemonManager(
        launchctl: TendLaunchctl { arguments in
            let status = try await launchctl.launchctl.run(arguments)
            if arguments.first == "kickstart" { socket.bringUp(bootID: "after") }
            return status
        },
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    try await manager.replaceRunningDaemon(client: TendIPCClient(socketPath: agentSocket, request: socket.request))

    #expect(spawned == 0)
    #expect(launchctl.kickstarts == [["kickstart", "-k", "gui/501/dev.open330.tendd"]])
}

@MainActor
@Test func reloadOfAnIncompatibleLaunchAgentLeavesLaunchdInCharge() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    socket.bringUp(minProtocol: 1, maxProtocol: 2)
    var spawned = 0
    let manager = DaemonManager(
        launchctl: launchctl.launchctl,
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    await #expect(throws: IncompatibleTenddError.self) {
        try await manager.replaceRunningDaemon(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    }
    #expect(spawned == 0)
    // Restarted through launchd only: no bootout, no stop.
    #expect(launchctl.recorded.allSatisfy { $0.first == "print" || $0.first == "kickstart" })
    #expect(launchctl.kickstarts == [["kickstart", "-k", "gui/501/dev.open330.tendd"]])
}

@MainActor
@Test func aFailedLaunchdProbeNeverFallsBackToSpawning() async throws {
    let launchctl = LaunchctlProbe(printFailure: 5)
    let socket = SocketProbe()
    var spawned = 0
    let manager = DaemonManager(
        launchctl: launchctl.launchctl,
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    await #expect(throws: TenddLaunchdProbeError.self) {
        try await manager.ensureRunning(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    }
    #expect(spawned == 0)
    #expect(launchctl.kickstarts.isEmpty)
}

@MainActor
@Test func aThrowingLaunchdProbeNeverFallsBackToSpawning() async throws {
    let socket = SocketProbe()
    var spawned = 0
    let manager = DaemonManager(
        launchctl: TendLaunchctl { _ in throw TendBoundedSubprocess.TimedOut(timeout: 5) },
        uid: testUID,
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    await #expect(throws: TenddLaunchdProbeError.self) {
        try await manager.ensureRunning(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    }
    #expect(spawned == 0)
}

@MainActor
@Test func reloadFailsWhenTheSocketIsHeldByATenddLaunchdDoesNotManage() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    // A stray tendd keeps answering with the same identity after kickstart -k.
    socket.bringUp(bootID: "stray")
    var spawned = 0
    let manager = DaemonManager(
        launchctl: launchctl.launchctl,
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        spawner: { _ in
            spawned += 1
            return { true }
        }
    )

    await #expect(throws: TenddLaunchAgentError.self) {
        try await manager.replaceRunningDaemon(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    }
    #expect(spawned == 0)
    #expect(launchctl.kickstarts == [["kickstart", "-k", "gui/501/dev.open330.tendd"]])
}

@MainActor
@Test func reloadFailsWhenALegacyTenddWithoutBootIDKeepsTheSocket() async throws {
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    socket.bringUp(bootID: nil)
    let manager = DaemonManager(
        launchctl: launchctl.launchctl,
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        socketOwnerPID: { _ in 4242 },
        spawner: { _ in { true } }
    )

    await #expect(throws: TenddLaunchAgentError.self) {
        try await manager.replaceRunningDaemon(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    }
}

@MainActor
@Test func reloadOfALegacyTenddSucceedsOnceTheSocketOwnerChanges() async throws {
    final class PID: @unchecked Sendable {
        let lock = NSLock()
        var value: Int32 = 100
    }
    let pid = PID()
    let launchctl = LaunchctlProbe(loaded: ["dev.open330.tendd"])
    let socket = SocketProbe()
    socket.bringUp(bootID: nil)
    let manager = DaemonManager(
        launchctl: TendLaunchctl { arguments in
            let status = try await launchctl.launchctl.run(arguments)
            if arguments.first == "kickstart" { pid.lock.withLock { pid.value = 200 } }
            return status
        },
        uid: testUID,
        readyAttempts: 2,
        readyInterval: .milliseconds(1),
        socketOwnerPID: { _ in pid.lock.withLock { pid.value } },
        spawner: { _ in { true } }
    )

    try await manager.replaceRunningDaemon(client: TendIPCClient(socketPath: agentSocket, request: socket.request))
    #expect(launchctl.kickstarts == [["kickstart", "-k", "gui/501/dev.open330.tendd"]])
}
