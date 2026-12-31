import CoreBluetooth

/// One connection to a recorder. It cannot be opened again after it closed.
@BluetoothActor
final class CoreBluetoothPeripheral: NSObject, RecordersPeripheral {
  /// More than a recorder sends while the application is busy. A link that
  /// loses data must end, because the driver could not notice the gap.
  private static let inboxLimit = 8 * 1024 * 1024

  nonisolated let id: UUID
  private let radio: CoreBluetoothRadio

  private var peer: (any Peer)?
  private var profile: RecordersGattProfile?
  private var notify: CBCharacteristic?
  private var command: CBCharacteristic?
  private var isClosed = false

  private let subscribed = Answer<Void>()
  private var inbox: [Data] = []
  private var inboxSize = 0
  private var arrived = Answer<Void>()
  private var writable = Answer<Void>()
  /// In the order of the writes. A cancelled write stays, because its
  /// acknowledgement still comes and must not count for the next one.
  private var acknowledgements: [Answer<Void>] = []
  private var discoveries: [CBUUID: Answer<Void>] = [:]
  private var reads: [ObjectIdentifier: Answer<Data>] = [:]

  nonisolated init(id: UUID, radio: CoreBluetoothRadio) {
    self.id = id
    self.radio = radio
    super.init()
  }

  func connect(profile: RecordersGattProfile) async throws {
    guard self.profile == nil else {
      throw RecordersPlatformError.Failed(reason: "this connection was used before")
    }
    self.profile = profile
    do {
      peer = try await radio.open(self)
      // CoreBluetooth never gives up by itself. The core cancels this call.
      try await subscribed.value()
    } catch {
      end(.Disconnected)
      throw error
    }
  }

  func disconnect() async throws {
    end(.Disconnected)
    try await radio.closed(id)
  }

  func maxWrite(kind: RecordersWriteKind) async throws -> UInt32 {
    UInt32(limit(try open().peer))
  }

  /// CoreBluetooth would split a longer value with response into several
  /// packets. The limit without response is the size of one packet.
  private func limit(_ peer: any Peer) -> Int {
    min(peer.maximumWriteValueLength(for: .withoutResponse), peer.maximumWriteValueLength(for: .withResponse))
  }

  func write(data: Data, kind: RecordersWriteKind) async throws {
    let (peer, command) = try open()
    guard data.count <= limit(peer) else {
      throw RecordersPlatformError.Failed(reason: "the value is too long for one packet")
    }
    switch kind {
    case .withResponse:
      let acknowledged = Answer<Void>()
      acknowledgements.append(acknowledged)
      peer.writeValue(data, for: command, type: .withResponse)
      try await acknowledged.value()
    case .withoutResponse:
      // CoreBluetooth drops the value when its queue is full.
      while !peer.canSendWriteWithoutResponse { try await writable.value() }
      try checkOpen()
      peer.writeValue(data, for: command, type: .withoutResponse)
    }
  }

  func receive() async throws -> Data {
    while inbox.isEmpty {
      try checkOpen()
      try await arrived.value()
    }
    let data = inbox.removeFirst()
    inboxSize -= data.count
    return data
  }

  func read(service: String, characteristic: String) async throws -> Data {
    let (peer, _) = try open()
    let wanted = CBUUID(string: characteristic)
    guard let service = peer.services?.first(where: { $0.uuid == CBUUID(string: service) }) else {
      throw RecordersPlatformError.Failed(reason: "the recorder has no such service")
    }
    if service.characteristics == nil {
      let discovered = discoveries[service.uuid] ?? Answer()
      discoveries[service.uuid] = discovered
      peer.discoverCharacteristics(nil, for: service)
      try await discovered.value()
      try checkOpen()
    }
    guard let found = service.characteristics?.first(where: { $0.uuid == wanted }), found !== notify else {
      throw RecordersPlatformError.Failed(reason: "the recorder has no such value")
    }
    let value = reads[ObjectIdentifier(found)] ?? Answer()
    reads[ObjectIdentifier(found)] = value
    peer.readValue(for: found)
    return try await value.value()
  }

  func checkOpen() throws {
    if isClosed { throw RecordersPlatformError.Disconnected }
  }

  private func open() throws -> (peer: any Peer, command: CBCharacteristic) {
    guard !isClosed, let peer, let command else { throw RecordersPlatformError.Disconnected }
    return (peer, command)
  }

  /// Ends the link, or the attempt to connect, which then fails with `problem`.
  /// What arrived before can still be received.
  func end(_ problem: RecordersPlatformError) {
    guard !isClosed else { return }
    isClosed = true
    subscribed.complete(.failure(problem))
    let lost = Result<Void, any Error>.failure(RecordersPlatformError.Disconnected)
    arrived.complete(lost)
    writable.complete(lost)
    acknowledgements.forEach { $0.complete(lost) }
    discoveries.values.forEach { $0.complete(lost) }
    reads.values.forEach { $0.complete(.failure(RecordersPlatformError.Disconnected)) }
    radio.close(self)
  }

  private func fail(_ reason: String) {
    end(.Failed(reason: reason))
  }

  // For the delegates, and for tests

  func didConnect(_ peer: any Peer) {
    // All services, because `read` can ask for any of them.
    peer.discoverServices(nil)
  }

  func didDiscoverServices(_ peer: any Peer, error: (any Error)?) {
    guard !isClosed, let profile else { return }
    if let error { return fail(error.localizedDescription) }
    guard let service = peer.services?.first(where: { $0.uuid == CBUUID(string: profile.service) }) else {
      return fail("the recorder does not have the expected service")
    }
    peer.discoverCharacteristics(nil, for: service)
  }

  func didDiscoverCharacteristics(_ peer: any Peer, of service: CBService, error: (any Error)?) {
    guard !isClosed, let profile else { return }
    if let discovered = discoveries.removeValue(forKey: service.uuid) {
      return discovered.complete((), error)
    }
    guard command == nil, service.uuid == CBUUID(string: profile.service) else { return }
    if let error { return fail(error.localizedDescription) }
    let characteristics = service.characteristics ?? []
    guard
      let notify = characteristics.first(where: { $0.uuid == CBUUID(string: profile.notify) }),
      !notify.properties.isDisjoint(with: [.notify, .indicate]),
      let command = characteristics.first(where: { $0.uuid == CBUUID(string: profile.write) }),
      !command.properties.isDisjoint(with: [.write, .writeWithoutResponse])
    else { return fail("the recorder does not have the expected characteristics") }
    self.notify = notify
    self.command = command
    peer.setNotifyValue(true, for: notify)
  }

  func didUpdateNotificationState(_ characteristic: CBCharacteristic, error: (any Error)?) {
    guard characteristic === notify else { return }
    if let error { return fail(error.localizedDescription) }
    guard characteristic.isNotifying else { return fail("the recorder stopped its notifications") }
    subscribed.succeed()
  }

  func didUpdateValue(_ characteristic: CBCharacteristic, _ data: Data?, error: (any Error)?) {
    guard !isClosed else { return }
    guard characteristic === notify else {
      reads.removeValue(forKey: ObjectIdentifier(characteristic))?.complete(data ?? Data(), error)
      return
    }
    if let error { return fail(error.localizedDescription) }
    guard let data, !data.isEmpty else { return }
    guard inboxSize + data.count <= Self.inboxLimit else { return fail("too many unread notifications") }
    inbox.append(data)
    inboxSize += data.count
    let arrived = self.arrived
    self.arrived = Answer()
    arrived.succeed()
  }

  func didWrite(error: (any Error)?) {
    guard !acknowledgements.isEmpty else { return }
    acknowledgements.removeFirst().complete((), error)
  }

  func isReadyToWrite() {
    guard !isClosed else { return }
    let writable = self.writable
    self.writable = Answer()
    writable.succeed()
  }
}

extension CoreBluetoothPeripheral: @preconcurrency CBPeripheralDelegate {
  func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: (any Error)?) {
    didDiscoverServices(peripheral, error: error)
  }

  func peripheral(
    _ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: (any Error)?
  ) {
    didDiscoverCharacteristics(peripheral, of: service, error: error)
  }

  func peripheral(
    _ peripheral: CBPeripheral, didUpdateNotificationStateFor characteristic: CBCharacteristic, error: (any Error)?
  ) {
    didUpdateNotificationState(characteristic, error: error)
  }

  func peripheral(
    _ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: (any Error)?
  ) {
    // The next value replaces `value`, so take it now.
    didUpdateValue(characteristic, characteristic.value, error: error)
  }

  func peripheral(
    _ peripheral: CBPeripheral, didWriteValueFor characteristic: CBCharacteristic, error: (any Error)?
  ) {
    didWrite(error: error)
  }

  func peripheralIsReady(toSendWriteWithoutResponse peripheral: CBPeripheral) {
    isReadyToWrite()
  }
}
