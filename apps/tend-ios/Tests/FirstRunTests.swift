import XCTest
@testable import Tend

/// Home's first-run card (docs/proposals/APPROACHABLE.md, P1): only on a
/// current, empty board and a current, empty history; a failed refresh
/// that keeps the last board takes it away again.
@MainActor
final class FirstRunTests: XCTestCase {
    override class func setUp() {
        DashboardClient.testProtocolClasses = [StubProtocol.self]
    }

    override func setUp() {
        StubProtocol.reset()
        CredentialStore.clear()
    }

    override func tearDown() {
        CredentialStore.clear()
    }

    private static let device = #"{"device":{"id":"dev_1","name":"phone"},"scope":["operate"],"features":["home","work"]}"#
    private static let fleet = #"{"hosts":[{"alias":"here","local":true,"state":"online","remote":{"agents":[]}}]}"#
    private static let emptyBoard = #"{"hosts":[{"alias":"here","local":true,"state":"online"}],"lanes":{"needs_you":{"groups":[]},"running":{"groups":[]},"finished":{"groups":[]}},"decision_hosts":[{"alias":"here","local":true}],"counts":{"your_turn":0,"coverage":"complete"}}"#
    private static let emptyHistory = #"{"hosts":[{"alias":"here","local":true,"history":{"items":[]}}]}"#

    private func operateModel() -> AppModel {
        let origin = try! ServerOrigin(parsing: "https://tend.test")
        CredentialStore.save(Pairing(origin: origin, device: PairedDevice(id: "dev_1", name: "phone"), token: "tdv_x", scope: .operate))
        return AppModel()
    }

    func testAnEmptyCurrentBoardShowsTheCardAndAFailedRefreshHidesIt() async {
        StubProtocol.on("/api/device", .init(status: 200, body: Self.device))
        StubProtocol.on("/api/device/fleet", .init(status: 200, body: Self.fleet), .init(status: 200, body: Self.fleet))
        StubProtocol.on("/api/device/home", .init(status: 200, body: Self.emptyBoard), .init(status: 500, body: #"{"error":"down"}"#))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: Self.emptyHistory))
        let model = operateModel()
        await model.refreshDevice()
        await model.refresh()
        await model.refreshHistory()
        XCTAssertTrue(model.showsFirstRun)

        await model.refresh()
        XCTAssertNotNil(model.visibleBoard, "the last board stays on screen")
        XCTAssertFalse(model.showsFirstRun, "but it is no longer a current reading")
    }

    func testEveryBoardHostNeedsItsHistory() async {
        let twoHosts = Self.emptyBoard.replacingOccurrences(
            of: #""hosts":[{"alias":"here","local":true,"state":"online"}]"#,
            with: #""hosts":[{"alias":"here","local":true,"state":"online"},{"alias":"mini","local":false,"state":"online"}]"#
        )
        StubProtocol.on("/api/device", .init(status: 200, body: Self.device))
        StubProtocol.on("/api/device/fleet", .init(status: 200, body: Self.fleet))
        StubProtocol.on("/api/device/home", .init(status: 200, body: twoHosts))
        StubProtocol.on("/api/decisions/history", .init(status: 200, body: Self.emptyHistory))
        let model = operateModel()
        await model.refreshDevice()
        await model.refresh()
        await model.refreshHistory()
        XCTAssertEqual(model.visibleBoard?.hosts.count, 2)
        XCTAssertFalse(model.showsFirstRun, "mini's history was not read")
    }
}
