import Foundation
import Testing
@testable import Tend

// Fleet stream events carry each host's content stamp: the app reads only
// the hosts that moved, skips what it already holds, and reconciliation
// leaves streamed reads to their streams.

private func deltaHost(_ alias: String, prompt: String = "hello") -> [String: Any] {
    [
        "alias": alias, "local": alias == "local", "mode": "control", "state": "online",
        "remote": [
            "panes": [] as [Any],
            "agents": [[
                "kind": "codex", "agent_session_id": "\(alias)-agent", "state": "working", "pane": "%1",
                "last_prompt": prompt,
            ]],
        ],
    ]
}

private func deltaResponse(_ hosts: [[String: Any]], revisions: [String: UInt64]? = nil) throws -> Data {
    var object: [String: Any] = ["ok": true, "protocol": 6, "fleet": ["generated_at": "now", "hosts": hosts]]
    if let revisions { object["fleet_revisions"] = revisions }
    var data = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    data.append(0x0A)
    return data
}

private func hosts(_ data: Data) throws -> [TendFleetHost] {
    try #require(JSONDecoder().decode(TendIPCResponse.self, from: data).fleet).hosts
}

private func update(_ host: String, stamp: UInt64?, resync: Bool? = nil) throws -> TendFleetUpdate {
    var object: [String: Any] = ["host": host, "state": "online"]
    if let stamp { object["content_revision"] = stamp }
    if let resync { object["resync"] = resync }
    return try JSONDecoder().decode(TendFleetUpdate.self, from: JSONSerialization.data(withJSONObject: object))
}

@Test func aPartialReadKeepsTheOtherHostsCachedAndReturnsStamps() throws {
    var cache = TendFleetHostDecodeCache()
    let full = try deltaResponse([deltaHost("local"), deltaHost("rtzr"), deltaHost("mini")], revisions: ["local": 1, "rtzr": 2, "mini": 3])
    let first = try #require(try cache.decode(full, partial: false))
    #expect(first.revisions == ["local": 1, "rtzr": 2, "mini": 3])
    #expect(cache.lastDecodedCount == 3)

    let one = try deltaResponse([deltaHost("rtzr", prompt: "moved")], revisions: ["rtzr": 7])
    let partial = try #require(try cache.decode(one, partial: true))
    #expect(partial.hosts.map(\.alias) == ["rtzr"])
    #expect(partial.revisions == ["rtzr": 7])
    #expect(cache.lastDecodedCount == 1)

    // The next whole read decodes nothing: the others were kept.
    let again = try deltaResponse([deltaHost("local"), deltaHost("rtzr", prompt: "moved"), deltaHost("mini")])
    let whole = try #require(try cache.decode(again, partial: false))
    #expect(cache.lastDecodedCount == 0)
    #expect(whole.hosts == (try hosts(again)))
    #expect(whole.revisions.isEmpty, "an older daemon sends no stamps")
}

@Test func aDeltaReplacesHostsInPlaceOrAsksForAWholeRead() throws {
    let current = try hosts(deltaResponse([deltaHost("local"), deltaHost("rtzr"), deltaHost("mini")]))
    let moved = try hosts(deltaResponse([deltaHost("rtzr", prompt: "moved")]))
    guard case .merged(let merged) = TendFleetDelta.merge(moved, requested: ["rtzr"], into: current) else {
        Issue.record("expected a merge")
        return
    }
    #expect(merged.map(\.alias) == ["local", "rtzr", "mini"])
    #expect(merged[1] == moved[0])
    #expect(merged[0] == current[0] && merged[2] == current[2])

    // A requested host the daemon no longer has, or one new to the app.
    #expect(TendFleetDelta.merge([], requested: ["rtzr"], into: current) == .needsFullRead)
    let fresh = try hosts(deltaResponse([deltaHost("new")]))
    #expect(TendFleetDelta.merge(fresh, requested: ["new"], into: current) == .needsFullRead)
}

@Suite @MainActor struct FleetDeltaModelTests {
    private func model() -> AppModel {
        AppModel(client: TendIPCClient(socketPath: "/tmp/tend-delta-\(UUID().uuidString).sock"))
    }

    @Test func updatesAtOrBelowTheHeldStampNeedNoRead() throws {
        let model = model()
        // No stamped stream yet: every update reads.
        #expect(model.fleetUpdateNeedsRead(try update("rtzr", stamp: 5)))

        model.fleetStreamConnected(deltas: true)
        model.adoptFleetRevisionsForTesting(["local": 10, "rtzr": 20])
        #expect(!model.fleetUpdateNeedsRead(try update("rtzr", stamp: 20)), "already on screen")
        #expect(!model.fleetUpdateNeedsRead(try update("rtzr", stamp: 19)), "older than what is held")
        #expect(model.fleetUpdateNeedsRead(try update("rtzr", stamp: 21)))
        #expect(model.fleetUpdateNeedsRead(try update("mini", stamp: 1)), "a host never read")
        #expect(model.fleetUpdateNeedsRead(try update("*", stamp: nil, resync: true)), "lag: read everything")
        #expect(model.fleetUpdateNeedsRead(try update("local", stamp: nil)), "an unstamped update")
    }

    @Test func aFailedReadCommitsNoStamp() async throws {
        let model = model()
        model.fleetStreamConnected(deltas: true)
        model.adoptFleetRevisionsForTesting(["local": 10, "rtzr": 20])
        #expect(model.fleetUpdateNeedsRead(try update("rtzr", stamp: 21)))
        // The read fails (no daemon behind this socket): stamp 21 is not on
        // screen, so the same update still needs a read.
        await model.refreshFleetForTesting()
        #expect(model.fleetUpdateNeedsRead(try update("rtzr", stamp: 21)))
        #expect(!model.fleetUpdateNeedsRead(try update("rtzr", stamp: 20)))
    }

    @Test func anOpenAskStreamWithAFailedReadStillReconciles() async {
        let model = model()
        model.askStreamForTesting(ready: true, dirty: false)
        #expect(model.streamedReadsForTesting.ask, "caught up: the stream carries Ask")
        model.askStreamForTesting(ready: true, dirty: true)
        // The stream asked for a read and it failed; no further event comes.
        await model.refreshAskForTesting()
        #expect(!model.streamedReadsForTesting.ask, "reconciliation keeps reading until one succeeds")
    }

    @Test func aDaemonWithoutStampsAlwaysReads() throws {
        let model = model()
        model.fleetStreamConnected(deltas: false)
        model.adoptFleetRevisionsForTesting(["rtzr": 20])
        #expect(model.fleetUpdateNeedsRead(try update("rtzr", stamp: 20)))
        #expect(!model.fleetDeltasLive)
    }
}

@Test func stampsAreHeldOnlyOnceTheReadIsApplied() throws {
    var stamps = TendFleetStamps()
    stamps.connected(deltas: true)
    let first = stamps.take()
    #expect(first?.full == true, "a whole read after the ack")
    stamps.committed(full: true, revisions: ["a": 5, "b": 7])
    let none = stamps.take()
    #expect(none == nil)

    let moved = stamps.needsRead(try update("a", stamp: 6))
    #expect(moved)
    let taken = stamps.take()
    let read = try #require(taken)
    #expect(!read.full && read.hosts == ["a"])
    // A later update for the same host while the read is out: kept.
    let later = stamps.needsRead(try update("a", stamp: 8))
    #expect(later)
    stamps.failed(read)
    let retry = stamps.take()
    #expect(retry?.hosts == ["a"], "the failed read is read again")
    stamps.committed(full: false, revisions: ["a": 8])
    let current = stamps.needsRead(try update("a", stamp: 8))
    #expect(!current)
    let nothing = stamps.take()
    #expect(nothing == nil)

    // A failed whole read is a whole read again.
    stamps.needFullRead()
    let wholeTaken = stamps.take()
    let whole = try #require(wholeTaken)
    stamps.failed(whole)
    let again = stamps.take()
    #expect(again?.full == true)
}

@Test func onlyReconciliationSkipsStreamedReads() {
    let light = TendStreamedReads(light: true, fleet: true, ask: true, pipeline: false)
    #expect(light == TendStreamedReads(light: true, fleet: true, ask: true, pipeline: false))
    #expect(light.fleet && light.ask && !light.pipeline)
    let full = TendStreamedReads(light: false, fleet: true, ask: true, pipeline: true)
    #expect(!full.fleet && !full.ask && !full.pipeline)
}

@Test func aLateAckOfAnEndedStreamIsNotLive() {
    var stream = TendStreamLiveness()
    let first = stream.opened()
    #expect(!stream.live)
    let firstReady = stream.ready(first)
    #expect(firstReady)
    #expect(stream.live)
    stream.ended(first)
    #expect(!stream.live)
    let lateReady = stream.ready(first)
    #expect(!lateReady, "the ack of an ended attempt")
    let second = stream.opened()
    stream.ended(first)
    let secondReady = stream.ready(second)
    #expect(secondReady)
    #expect(stream.live, "an old attempt's end does not touch the new one")
    stream.reset()
    #expect(!stream.live)
}

@Test func aRestingPointerStopsThePollOnlyWhenNothingIsHappening() {
    #expect(TendMenuBarPolling.rests(busy: false, sinceMove: TendMenuBarPolling.restAfter))
    #expect(!TendMenuBarPolling.rests(busy: false, sinceMove: 0.5))
    #expect(!TendMenuBarPolling.rests(busy: true, sinceMove: 60), "hover, fold or animation")
    #expect(!TendMenuBarPolling.rests(busy: false, sinceMove: 60, sinceMiss: 10), "events missed a move lately")
    #expect(TendMenuBarPolling.rests(busy: false, sinceMove: 60, sinceMiss: TendMenuBarPolling.missBackoff))
}

@Test func anOlderFullReadArrivingAfterANewerStreamReadIsDropped() {
    var fence = TendReadFence()
    let full = fence.begin()   // reconciliation starts its Ask read
    let stream = fence.begin() // the stream asks for a read meanwhile
    let streamApplies = fence.adopt(stream)
    #expect(streamApplies)
    let fullApplies = fence.adopt(full)
    #expect(!fullApplies, "the older full response must not overwrite it")
    let next = fence.begin()
    let nextApplies = fence.adopt(next)
    #expect(nextApplies)
}
