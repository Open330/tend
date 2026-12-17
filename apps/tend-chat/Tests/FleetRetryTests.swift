import Foundation
import Testing
@testable import Tend_Chat

/// A fetch that fails while the live signal is open, and the link as the
/// app leaves the front and comes back.
@Suite struct FleetRetryTests {
    @Test func failedFetchWhileLiveIsTriedAgainSoon() {
        #expect(FleetLink.live.pollEvery(4, seen: true, failedFetches: 0) == 30, "all well: the signal wakes it")
        #expect((1...7).map { FleetLink.live.pollEvery(4, seen: true, failedFetches: $0) } == [2, 4, 8, 16, 30, 30, 30])
        #expect(FleetLink.live.pollEvery(4, seen: true, failedFetches: 1_000) == 30)
        // A poll set slower than the live poll still retries soon, and
        // never waits past the live poll.
        #expect(FleetLink.live.pollEvery(60, seen: true, failedFetches: 1) == 2)
        #expect(FleetLink.live.pollEvery(60, seen: true, failedFetches: 9) == 30)
    }

    @Test func onlyPassingFaultsAreRetriedSoon() {
        #expect(FleetLink.retriesSoon(ChatError.transport("offline")))
        #expect(FleetLink.retriesSoon(ChatError.server(408, "timeout")))
        for status in [500, 502, 503, 504, 599] {
            #expect(FleetLink.retriesSoon(ChatError.server(status, "")), "\(status)")
        }
        // These would only fail again faster: the usual poll.
        for status in [400, 404, 409, 429, 499] {
            #expect(!FleetLink.retriesSoon(ChatError.server(status, "")), "\(status)")
        }
        #expect(!FleetLink.retriesSoon(ChatError.notAllowed))
        #expect(!FleetLink.retriesSoon(ChatError.signedOut))
        #expect(!FleetLink.retriesSoon(ChatError.off("turned off")), "501")
        #expect(!FleetLink.retriesSoon(ChatError.undecodable("bad json")))
        #expect(!FleetLink.retriesSoon(CancellationError()))
        #expect(!FleetLink.retriesSoon(URLError(.notConnectedToInternet)), "the client maps these to transport")
    }

    @Test func aNonPassingFaultKeepsTheLivePoll() {
        // As ChatStore counts: a 429 after two transport faults ends the run.
        var failures = 0
        for error: any Error in [ChatError.transport("a"), ChatError.transport("b"), ChatError.server(429, "slow down")] {
            failures = FleetLink.retriesSoon(error) ? failures + 1 : 0
        }
        #expect(failures == 0)
        #expect(FleetLink.live.pollEvery(4, seen: true, failedFetches: failures) == 30)
        failures = FleetLink.retriesSoon(ChatError.server(503, "")) ? failures + 1 : 0
        #expect(FleetLink.live.pollEvery(4, seen: true, failedFetches: failures) == 2)
    }

    @Test func retryOnlyChangesTheLivePoll() {
        // Without the signal the poll already comes as set.
        #expect(FleetLink.down(failures: 2).pollEvery(4, seen: true, failedFetches: 3) == 4)
        #expect(FleetLink.unsupported.pollEvery(4, seen: true, failedFetches: 3) == 4)
        #expect(FleetLink.off.pollEvery(4, seen: false, failedFetches: 3) == 15, "in the background: 15 s at most")
        #expect(FleetLink.off.pollEvery(60, seen: false, failedFetches: 3) == 60)
    }

    @Test func retryIsDueByTheTicker() {
        let fetched = ContinuousClock.now
        let every = FleetLink.live.pollEvery(4, seen: true, failedFetches: 1)
        #expect(!FleetLink.pollDue(lastFetch: fetched, now: fetched.advanced(by: .seconds(1.5)), every: every))
        #expect(FleetLink.pollDue(lastFetch: fetched, now: fetched.advanced(by: .seconds(2)), every: every))
        // The retry is never sooner than the pacer's shortest gap.
        #expect(FleetLink.fetchRetry(failures: 1) >= FleetLink.minGap)
        #expect(FleetLink.fetchRetry(failures: 0) == FleetLink.fetchRetry(failures: 1))
    }

    @Test func leavingTheScreenKeepsTheBackoff() {
        #expect(FleetLink.live.leavingScreen == .down(failures: 0), "nothing failed: reopened at once on return")
        #expect(FleetLink.down(failures: 3).leavingScreen == .down(failures: 3), "a backoff under way is kept")
        #expect(FleetLink.unsupported.leavingScreen == .unsupported, "an older tend stays polling only")
        #expect(FleetLink.off.leavingScreen == .off)
        // Coming back after leaving while live: the stream opens soon.
        if case .down(let failures) = FleetLink.live.leavingScreen {
            #expect(FleetLink.reconnectDelay(failures: failures) == 0.5)
        } else {
            Issue.record("a live link must be down after leaving the screen")
        }
        // In the background the poll is no faster than 15 s.
        #expect(FleetLink.live.leavingScreen.pollEvery(4, seen: false) == 15)
    }
}
