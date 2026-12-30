#if SIMULATED
  import Foundation
  import RecorderKit

  func platform() -> Platform {
    let recorder = SimulatedRecorder()
    return Platform(bluetooth: recorder, hotspot: recorder)
  }

  /// The platform protocols over a recorder that exists only in memory.
  private actor SimulatedRecorder: RecordersBluetooth, RecordersPeripheral, RecordersHotspot {
    private let simulator = ToySimulator(registered: true, bytes: 2_000_000)

    func scan(services: [String], duration: TimeInterval) async throws -> [RecordersAdvertisement] {
      try await Task.sleep(for: .seconds(1))
      let data = RecordersManufacturerData(company: 0xffff, data: simulator.advertisement())
      return [RecordersAdvertisement(peripheral: "toy", name: "Toy", manufacturerData: [data], rssi: -40)]
    }

    nonisolated func peripheral(peripheral: String) throws -> any RecordersPeripheral { self }

    func connect(profile: RecordersGattProfile) async throws {
      if !simulator.connect() { throw RecordersPlatformError.Disconnected }
    }

    func disconnect() async throws { simulator.disconnect() }

    func maxWrite(kind: RecordersWriteKind) async throws -> UInt32 { 180 }

    func write(data: Data, kind: RecordersWriteKind) async throws { simulator.write(data: data) }

    func receive() async throws -> Data {
      while true {
        if let data = simulator.nextNotification() { return data }
        if !simulator.isConnected() { throw RecordersPlatformError.Disconnected }
        // The simulator has no callback.
        try await Task.sleep(for: .milliseconds(5))
      }
    }

    func read(service: String, characteristic: String) async throws -> Data { Data([simulator.battery()]) }

    func join(access: RecordersHotspotAccess) async throws {
      if !simulator.join(ssid: access.ssid(), password: access.password()) {
        throw RecordersPlatformError.Failed(reason: "wrong password")
      }
    }

    func leave() async throws { simulator.leave() }
  }
#endif
