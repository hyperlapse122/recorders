import Foundation
import Testing

@testable import RecorderKit

/// iOS, with a clock that a test moves.
private final class FakePhoneSettings: WiFiSettings, @unchecked Sendable {
  private let lock = NSLock()
  private var state = State()

  struct State {
    var events: [String] = []
    var address: UInt32? = 1
    var sharesConnection = false
    /// After which request the address changes.
    var joinsAtRequest: Int?
    var requests = 0
    var alreadyJoinedAtRequest: Int?
    var refusal: RecordersPlatformError?
    var isHeld = false
    var held: CheckedContinuation<Void, Never>?
    var slept = Duration.zero
  }

  func with<T>(_ body: (inout State) -> T) -> T { lock.withLock { body(&state) } }
  var events: [String] { with { $0.events } }

  func sleep(_ duration: Duration) async throws {
    try Task.checkCancellation()
    with {
      if duration == WiFiHotspot.networkStart { $0.events.append("wait") }
      $0.slept += duration
    }
    await Task.yield()
  }

  func apply(ssid: String, password: String) async throws -> WiFiAnswer {
    await withCheckedContinuation { continuation in
      let isHeld = with {
        $0.events.append("apply \(ssid)")
        $0.requests += 1
        if $0.isHeld { $0.held = continuation }
        return $0.isHeld
      }
      if !isHeld { continuation.resume() }
    }
    if let refusal = with({ $0.refusal }) { throw refusal }
    return with {
      if $0.requests == $0.alreadyJoinedAtRequest { return .alreadyJoined }
      if $0.requests == $0.joinsAtRequest { $0.address = 2 }
      return .saved
    }
  }

  func answer() { with { $0.held }?.resume() }
  func remove(ssid: String) { with { $0.events.append("remove \(ssid)") } }
  func address() -> UInt32? { with { $0.address } }
  func sharesConnection() -> Bool { with { $0.sharesConnection } }

  func eventually(_ event: String) async throws {
    let limit = ContinuousClock.now + .seconds(5)
    while !events.contains(event) {
      try #require(ContinuousClock.now < limit, "\(event)")
      await Task.yield()
    }
  }
}

@Suite(.timeLimit(.minutes(1)))
struct HotspotTests {
  private let phone = FakePhoneSettings()
  private let hotspot: WiFiHotspot

  init() {
    let phone = self.phone
    hotspot = WiFiHotspot(settings: phone, sleep: { try await phone.sleep($0) })
  }

  private func join() async throws { try await hotspot.join(ssid: "REC", password: "password") }

  @Test func asksOnlyAfterTheRecorderHadTimeAndRemovesTheNetworkAfterwards() async throws {
    phone.with { $0.joinsAtRequest = 1 }
    try await join()
    #expect(phone.events == ["wait", "apply REC"])
    try await hotspot.leave()
    try await hotspot.leave()
    #expect(phone.events == ["wait", "apply REC", "remove REC"])
  }

  @Test func asksAgainWhenIOSReportsSuccessWithoutJoining() async throws {
    phone.with { $0.joinsAtRequest = 2 }
    try await join()
    #expect(phone.events == ["wait", "apply REC", "apply REC"])
    #expect(phone.with { $0.slept } == .seconds(11))
  }

  @Test func acceptsTheSameAddressWhenIOSIsAlreadyJoined() async throws {
    phone.with { $0.alreadyJoinedAtRequest = 2 }
    try await join()
    try await hotspot.leave()
    #expect(phone.events == ["wait", "apply REC", "apply REC", "remove REC"])
  }

  @Test func keepsANetworkThatTheUserJoined() async throws {
    phone.with { $0.alreadyJoinedAtRequest = 1 }
    try await join()
    try await hotspot.leave()
    #expect(phone.events == ["wait", "apply REC"])
  }

  @Test func aDeclinedRequestFailsAndLeavesNothingBehind() async throws {
    phone.with { $0.refusal = .PermissionDenied(reason: "Wi-Fi") }
    await #expect(throws: RecordersPlatformError.PermissionDenied(reason: "Wi-Fi")) { try await join() }
    phone.with { $0.refusal = nil; $0.joinsAtRequest = 2 }
    try await join()
  }

  @Test func joinsOnlyWhilePersonalHotspotIsOff() async throws {
    phone.with { $0.sharesConnection = true; $0.joinsAtRequest = 1 }
    await #expect(throws: RecordersPlatformError.self) { try await join() }
    try await hotspot.leave()
    #expect(phone.events == [])
    phone.with { $0.sharesConnection = false }
    try await join()
    #expect(phone.events == ["wait", "apply REC"])
  }

  @Test func leavingWaitsForTheAnswerOfACancelledJoinAndRemovesItsNetwork() async throws {
    phone.with { $0.isHeld = true }
    let joining = Task { try await join() }
    try await phone.eventually("apply REC")
    joining.cancel()
    let leaving = Task { try await hotspot.leave() }
    for _ in 0..<20 { await Task.yield() }
    #expect(phone.events == ["wait", "apply REC"])
    phone.answer()
    try await leaving.value
    await #expect(throws: CancellationError.self) { try await joining.value }
    #expect(phone.events == ["wait", "apply REC", "remove REC"])
  }

  @Test func aSecondJoinDoesNotDisturbTheFirst() async throws {
    phone.with { $0.joinsAtRequest = 1 }
    try await join()
    await #expect(throws: RecordersPlatformError.self) {
      try await hotspot.join(ssid: "OTHER", password: "password")
    }
    #expect(phone.events == ["wait", "apply REC"])
  }
}
