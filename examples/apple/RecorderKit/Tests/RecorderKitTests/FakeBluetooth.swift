import CoreBluetooth
import Testing

@testable import RecorderKit

let profile = RecordersGattProfile(
  service: "0000aa00-0000-1000-8000-00805f9b34fb",
  notify: "0000aa01-0000-1000-8000-00805f9b34fb",
  write: "0000aa02-0000-1000-8000-00805f9b34fb")

struct Broken: Error {}

/// Waits until the code under test asked the system for something.
@BluetoothActor
func eventually(_ what: Comment, _ condition: () -> Bool) async throws {
  let limit = ContinuousClock.now + .seconds(5)
  while !condition() {
    try #require(ContinuousClock.now < limit, what)
    await Task.yield()
  }
}

final class FakeCentral: Central {
  var state = CBManagerState.poweredOn
  var scans: [String] = []
  var allowsDuplicates = false
  var connected: [UUID] = []
  var cancelled: [UUID] = []
  var peers: [FakePeer] = []

  func scanForPeripherals(withServices services: [CBUUID]?, options: [String: Any]?) {
    scans.append("start")
    allowsDuplicates = options?[CBCentralManagerScanOptionAllowDuplicatesKey] as? Bool ?? false
  }
  func stopScan() { scans.append("stop") }
  func peer(id: UUID) -> (any Peer)? { peers.first { $0.identifier == id } }
  func connect(_ peer: any Peer) {
    connected.append(peer.identifier)
    (peer as? FakePeer)?.state = .connecting
  }
  func cancelConnection(_ peer: any Peer) { cancelled.append(peer.identifier) }
}

final class FakeCharacteristic: CBMutableCharacteristic {
  var notifies = false
  override var isNotifying: Bool { notifies }

  init(_ id: String, _ properties: CBCharacteristicProperties) {
    super.init(type: CBUUID(string: id), properties: properties, value: nil, permissions: [])
  }
}

final class FakePeer: Peer {
  let identifier = UUID()
  var state = CBPeripheralState.disconnected
  var services: [CBService]?
  weak var delegate: (any CBPeripheralDelegate)?
  var canSendWriteWithoutResponse = true
  var packet = 244
  var calls: [String] = []
  var written: [Data] = []

  let notify = FakeCharacteristic(profile.notify, .notify)
  let command = FakeCharacteristic(profile.write, [.write, .writeWithoutResponse])
  let battery = FakeCharacteristic("2A19", .read)
  let service = CBMutableService(type: CBUUID(string: profile.service), primary: true)
  let batteryService = CBMutableService(type: CBUUID(string: "180F"), primary: true)

  func maximumWriteValueLength(for type: CBCharacteristicWriteType) -> Int {
    type == .withResponse ? 512 : packet
  }
  func discoverServices(_ services: [CBUUID]?) { calls.append("services") }
  func discoverCharacteristics(_ characteristics: [CBUUID]?, for service: CBService) {
    calls.append("characteristics \(service.uuid)")
  }
  func setNotifyValue(_ enabled: Bool, for characteristic: CBCharacteristic) { calls.append("subscribe") }
  func writeValue(_ data: Data, for characteristic: CBCharacteristic, type: CBCharacteristicWriteType) {
    calls.append(type == .withResponse ? "write" : "send")
    written.append(data)
  }
  func readValue(for characteristic: CBCharacteristic) { calls.append("read \(characteristic.uuid)") }
}

/// A radio with one recorder in range.
@BluetoothActor
final class Phone {
  let central = FakeCentral()
  let peer = FakePeer()
  let radio: CoreBluetoothRadio

  init(closeLimit: Duration = .seconds(60)) {
    let central = self.central
    central.peers = [peer]
    nonisolated(unsafe) let made = central
    radio = CoreBluetoothRadio(closeLimit: closeLimit) { _ in made }
  }

  func link() throws -> CoreBluetoothPeripheral {
    try #require(radio.peripheral(peripheral: peer.identifier.uuidString) as? CoreBluetoothPeripheral)
  }

  /// Answers everything until the subscription, which stays open.
  func answerUntilSubscribing(_ link: CoreBluetoothPeripheral) async throws {
    let attempts = central.connected.count
    peer.calls = []
    try await eventually("connects") { central.connected.count > attempts || peer.state == .connecting }
    peer.state = .connected
    radio.didConnect(peer)
    #expect(peer.calls == ["services"])
    peer.services = [peer.service, peer.batteryService]
    link.didDiscoverServices(peer, error: nil)
    peer.service.characteristics = [peer.notify, peer.command]
    link.didDiscoverCharacteristics(peer, of: peer.service, error: nil)
    #expect(peer.calls.last == "subscribe")
  }

  func subscribed(_ link: CoreBluetoothPeripheral) {
    peer.notify.notifies = true
    link.didUpdateNotificationState(peer.notify, error: nil)
  }

  func connected() async throws -> CoreBluetoothPeripheral {
    let link = try link()
    let connecting = Task { try await link.connect(profile: profile) }
    try await answerUntilSubscribing(link)
    subscribed(link)
    try await connecting.value
    peer.calls = []
    return link
  }

  func notify(_ link: CoreBluetoothPeripheral, _ bytes: UInt8...) {
    link.didUpdateValue(peer.notify, Data(bytes), error: nil)
  }

  func loseLink() {
    peer.state = .disconnected
    radio.didDisconnect(peer, problem: .Disconnected)
  }
}
