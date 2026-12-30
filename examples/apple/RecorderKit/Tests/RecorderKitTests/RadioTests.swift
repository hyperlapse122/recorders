import CoreBluetooth
import Testing

@testable import RecorderKit

@BluetoothActor
@Suite(.timeLimit(.minutes(1)))
struct RadioTests {
  let phone = Phone()

  @Test func returnsEachPeripheralOnceAndMergesItsPackets() async throws {
    let scan = Task { try await phone.radio.scan(services: [], duration: 0.05) }
    try await eventually("scans") { phone.central.scans == ["start"] }
    #expect(phone.central.allowsDuplicates)
    phone.radio.didDiscover(phone.peer, name: nil, manufacturerData: Data([0x5d, 0x00, 7, 8]), rssi: -60)
    phone.radio.didDiscover(phone.peer, name: "Recorder", manufacturerData: nil, rssi: 127)
    phone.radio.didDiscover(phone.peer, name: nil, manufacturerData: nil, rssi: 127)
    let found = try await scan.value
    #expect(
      found == [
        RecordersAdvertisement(
          peripheral: phone.peer.identifier.uuidString, name: "Recorder",
          manufacturerData: [RecordersManufacturerData(company: 0x5d, data: Data([7, 8]))], rssi: -60)
      ])
    #expect(phone.central.scans == ["start", "stop"])
  }

  @Test func stopsTheScanWhenItIsCancelled() async throws {
    let scan = Task { try await phone.radio.scan(services: [], duration: 600) }
    try await eventually("scans") { phone.central.scans == ["start"] }
    scan.cancel()
    await #expect(throws: CancellationError.self) { try await scan.value }
    #expect(phone.central.scans == ["start", "stop"])
  }

  @Test func aCancelledScanDoesNotStopTheNextOne() async throws {
    let first = Task { try await phone.radio.scan(services: [], duration: 600) }
    try await eventually("scans") { phone.central.scans == ["start"] }
    let second = Task { try await phone.radio.scan(services: [], duration: 600) }
    for _ in 0..<20 { await Task.yield() }
    first.cancel()
    _ = await first.result
    #expect(phone.central.scans == ["start"])
    second.cancel()
    _ = await second.result
    #expect(phone.central.scans == ["start", "stop"])
  }

  @Test func reportsThatBluetoothWasSwitchedOffDuringTheScan() async throws {
    let scan = Task { try await phone.radio.scan(services: [], duration: 600) }
    try await eventually("scans") { phone.central.scans == ["start"] }
    phone.central.state = .poweredOff
    phone.radio.stateDidChange()
    await #expect(throws: RecordersPlatformError.Failed(reason: "Bluetooth is off")) { try await scan.value }
    #expect(phone.central.scans == ["start"])
  }

  @Test func waitsForTheAnswerOfTheUser() async throws {
    phone.central.state = .unknown
    let scan = Task { try await phone.radio.scan(services: [], duration: 600) }
    for _ in 0..<20 { await Task.yield() }
    #expect(phone.central.scans.isEmpty)
    phone.central.state = .unauthorized
    phone.radio.stateDidChange()
    await #expect(throws: RecordersPlatformError.PermissionDenied(reason: "Bluetooth")) { try await scan.value }
  }

  @Test func rejectsAHandleThatIsNotOne() {
    #expect(throws: RecordersPlatformError.self) { try phone.radio.peripheral(peripheral: "42") }
  }
}
