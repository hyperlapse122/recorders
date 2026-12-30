import CoreBluetooth
import Testing

@testable import RecorderKit

@BluetoothActor
@Suite(.timeLimit(.minutes(1)))
struct PeripheralTests {
  let phone = Phone()
  var peer: FakePeer { phone.peer }

  @Test func waitsForTheConfirmedSubscriptionAndKeepsWhatArrivedBefore() async throws {
    let link = try phone.link()
    var isConnected = false
    let connecting = Task {
      try await link.connect(profile: profile)
      isConnected = true
    }
    try await phone.answerUntilSubscribing(link)
    phone.notify(link, 1)
    for _ in 0..<20 { await Task.yield() }
    #expect(!isConnected)
    phone.subscribed(link)
    try await connecting.value
    #expect(try await link.receive() == Data([1]))
  }

  @Test func failsWhenTheSubscriptionIsRefused() async throws {
    let link = try phone.link()
    let connecting = Task { try await link.connect(profile: profile) }
    try await phone.answerUntilSubscribing(link)
    link.didUpdateNotificationState(peer.notify, error: Broken())
    await #expect(throws: RecordersPlatformError.self) { try await connecting.value }
    #expect(phone.central.cancelled == [peer.identifier])
  }

  @Test func failsWithoutTheExpectedService() async throws {
    let link = try phone.link()
    let connecting = Task { try await link.connect(profile: profile) }
    try await eventually("connects") { peer.state == .connecting }
    peer.services = [peer.batteryService]
    link.didDiscoverServices(peer, error: nil)
    await #expect(throws: RecordersPlatformError.self) { try await connecting.value }
    #expect(phone.central.cancelled == [peer.identifier])
  }

  @Test func cancellingClosesAnAttemptThatIsNeverAnswered() async throws {
    let link = try phone.link()
    let connecting = Task { try await link.connect(profile: profile) }
    try await eventually("connects") { peer.state == .connecting }
    connecting.cancel()
    await #expect(throws: CancellationError.self) { try await connecting.value }
    #expect(phone.central.cancelled == [peer.identifier])
    // CoreBluetooth connected at the same moment.
    phone.radio.didConnect(peer)
    #expect(phone.central.cancelled.count == 2)
    #expect(peer.calls.isEmpty)
  }

  @Test func disconnectingAbandonsAnAttempt() async throws {
    let link = try phone.link()
    let connecting = Task { try await link.connect(profile: profile) }
    try await eventually("connects") { peer.state == .connecting }
    let disconnecting = Task { try await link.disconnect() }
    await #expect(throws: RecordersPlatformError.Disconnected) { try await connecting.value }
    phone.loseLink()
    try await disconnecting.value
  }

  @Test func aNewLinkWaitsForTheEndOfThePreviousOne() async throws {
    let first = try await phone.connected()
    let disconnecting = Task { try await first.disconnect() }
    try await eventually("disconnects") { !phone.central.cancelled.isEmpty }
    let second = try phone.link()
    let connecting = Task { try await second.connect(profile: profile) }
    for _ in 0..<20 { await Task.yield() }
    #expect(phone.central.connected.count == 1)
    phone.loseLink()
    try await disconnecting.value
    try await phone.answerUntilSubscribing(second)
    phone.subscribed(second)
    try await connecting.value
  }

  @Test func doesNotWaitForeverForTheEndOfALink() async throws {
    let phone = Phone(closeLimit: .milliseconds(20))
    let link = try await phone.connected()
    try await link.disconnect()
    // A later loss belongs to the later link.
    let next = try await phone.connected()
    phone.loseLink()
    await #expect(throws: RecordersPlatformError.Disconnected) { try await next.receive() }
  }

  @Test func sendsWithoutResponseOnlyWhenCoreBluetoothHasRoom() async throws {
    let link = try await phone.connected()
    peer.canSendWriteWithoutResponse = false
    let writing = Task { try await link.write(data: Data([1]), kind: .withoutResponse) }
    for _ in 0..<20 { await Task.yield() }
    #expect(peer.written.isEmpty)
    peer.canSendWriteWithoutResponse = true
    link.isReadyToWrite()
    try await writing.value
    #expect(peer.calls == ["send"])
  }

  @Test func aCancelledWriteIsNotSentLater() async throws {
    let link = try await phone.connected()
    peer.canSendWriteWithoutResponse = false
    let writing = Task { try await link.write(data: Data([1]), kind: .withoutResponse) }
    for _ in 0..<20 { await Task.yield() }
    writing.cancel()
    _ = await writing.result
    peer.canSendWriteWithoutResponse = true
    link.isReadyToWrite()
    for _ in 0..<20 { await Task.yield() }
    #expect(peer.written.isEmpty)
  }

  @Test func theAcknowledgementOfACancelledWriteDoesNotCountForTheNext() async throws {
    let link = try await phone.connected()
    let first = Task { try await link.write(data: Data([1]), kind: .withResponse) }
    try await eventually("writes") { peer.written.count == 1 }
    first.cancel()
    _ = await first.result
    var isAcknowledged = false
    let second = Task {
      try await link.write(data: Data([2]), kind: .withResponse)
      isAcknowledged = true
    }
    try await eventually("writes") { peer.written.count == 2 }
    link.didWrite(error: nil)
    for _ in 0..<20 { await Task.yield() }
    #expect(!isAcknowledged)
    link.didWrite(error: nil)
    try await second.value
    #expect(peer.calls == ["write", "write"])
  }

  @Test func rejectsAValueThatDoesNotFitIntoOnePacket() async throws {
    let link = try await phone.connected()
    peer.packet = 20
    #expect(try await link.maxWrite(kind: .withResponse) == 20)
    #expect(try await link.maxWrite(kind: .withoutResponse) == 20)
    await #expect(throws: RecordersPlatformError.self) {
      try await link.write(data: Data(count: 21), kind: .withResponse)
    }
    #expect(peer.written.isEmpty)
  }

  @Test func receivesInOrderAndDropsEmptyNotifications() async throws {
    let link = try await phone.connected()
    let receiving = Task { try await link.receive() }
    for _ in 0..<20 { await Task.yield() }
    phone.notify(link, 1)
    phone.notify(link)
    phone.notify(link, 2)
    #expect(try await receiving.value == Data([1]))
    #expect(try await link.receive() == Data([2]))
  }

  @Test func readsAValueOfAnotherService() async throws {
    let link = try await phone.connected()
    let reading = Task { try await link.read(service: "180f", characteristic: "2a19") }
    try await eventually("discovers") { !peer.calls.isEmpty }
    peer.batteryService.characteristics = [peer.battery]
    link.didDiscoverCharacteristics(peer, of: peer.batteryService, error: nil)
    try await eventually("reads") { peer.calls.count == 2 }
    link.didUpdateValue(peer.battery, Data([87]), error: nil)
    #expect(try await reading.value == Data([87]))
  }

  @Test func aLostLinkFailsThePendingCallsAfterTheQueueIsRead() async throws {
    let link = try await phone.connected()
    let writing = Task { try await link.write(data: Data([1]), kind: .withResponse) }
    try await eventually("writes") { peer.written.count == 1 }
    phone.notify(link, 9)
    phone.loseLink()
    await #expect(throws: RecordersPlatformError.Disconnected) { try await writing.value }
    #expect(try await link.receive() == Data([9]))
    await #expect(throws: RecordersPlatformError.Disconnected) { try await link.receive() }
    #expect(phone.central.cancelled.isEmpty)
  }

  @Test func disconnectingFailsThePendingReceiveAndCanBeRepeated() async throws {
    let link = try await phone.connected()
    let receiving = Task { try await link.receive() }
    for _ in 0..<20 { await Task.yield() }
    let disconnecting = Task { try await link.disconnect() }
    await #expect(throws: RecordersPlatformError.Disconnected) { try await receiving.value }
    phone.loseLink()
    try await disconnecting.value
    try await link.disconnect()
    #expect(phone.central.cancelled.count == 1)
  }

  @Test func switchingBluetoothOffEndsTheLink() async throws {
    let link = try await phone.connected()
    phone.central.state = .poweredOff
    phone.radio.stateDidChange()
    await #expect(throws: RecordersPlatformError.Disconnected) { try await link.receive() }
    #expect(phone.central.cancelled.isEmpty)
  }

  @Test func endsTheLinkInsteadOfLosingANotification() async throws {
    let link = try await phone.connected()
    let half = Data(count: 4 * 1024 * 1024)
    for _ in 0..<2 { link.didUpdateValue(peer.notify, half, error: nil) }
    #expect(phone.central.cancelled.isEmpty)
    phone.notify(link, 1)
    #expect(phone.central.cancelled == [peer.identifier])
  }
}
