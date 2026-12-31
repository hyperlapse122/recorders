// The platform traits in Swift, over the simulated recorder.

import Foundation

/// Wakes the readers of a value that changed.
final class Signal: @unchecked Sendable {
  private let lock = NSLock()
  private var count = 0
  private var waiting: [CheckedContinuation<Void, Never>] = []

  var current: Int { lock.withLock { count } }

  func raise() {
    let ready = lock.withLock {
      count += 1
      defer { waiting = [] }
      return waiting
    }
    ready.forEach { $0.resume() }
  }

  func wait(after seen: Int) async {
    await withTaskCancellationHandler {
      await withCheckedContinuation { continuation in
        let ready = lock.withLock {
          if count != seen || Task.isCancelled { return true }
          waiting.append(continuation)
          return false
        }
        if ready { continuation.resume() }
      }
    } onCancel: {
      raise()
    }
  }
}

struct RadioIsBroken: Error {}

final class Air: RecordersBluetooth, RecordersPeripheral, RecordersHotspot, @unchecked Sendable {
  let simulator: RecordersToySimulator
  private let signal = Signal()
  private let lock = NSLock()
  private var scanError: (any Error)?
  private var printedAccess = ""

  init(simulator: RecordersToySimulator) {
    self.simulator = simulator
  }

  var whatPrintShowed: String { lock.withLock { printedAccess } }

  func failNextScan(_ error: any Error) {
    lock.withLock { scanError = error }
  }

  // RecordersBluetooth

  func scan(services: [String], duration: TimeInterval) async throws -> [RecordersAdvertisement] {
    let error = lock.withLock {
      defer { scanError = nil }
      return scanError
    }
    if let error { throw error }
    try await Task.sleep(for: .seconds(duration))
    let data = RecordersManufacturerData(company: 0xffff, data: simulator.advertisement())
    return [
      RecordersAdvertisement(peripheral: "toy", name: "Toy", manufacturerData: [data], rssi: -40)
    ]
  }

  func peripheral(peripheral: String) throws -> RecordersPeripheral { self }

  // RecordersPeripheral

  func connect(profile: RecordersGattProfile) async throws {
    if !simulator.connect() { throw RecordersPlatformError.Disconnected }
  }

  func disconnect() async throws {
    simulator.disconnect()
    signal.raise()
  }

  func maxWrite(kind: RecordersWriteKind) async throws -> UInt32 { 180 }

  func write(data: Data, kind: RecordersWriteKind) async throws {
    simulator.write(data: data)
    signal.raise()
  }

  func receive() async throws -> Data {
    while true {
      let seen = signal.current
      if let data = simulator.nextNotification() {
        // A slow radio leaves time to cancel.
        let isDeleted = data.starts(with: Data("DELETED".utf8))
        try await Task.sleep(for: .milliseconds(isDeleted ? 200 : 1))
        return data
      }
      if !simulator.isConnected() { throw RecordersPlatformError.Disconnected }
      await signal.wait(after: seen)
    }
  }

  func read(service: String, characteristic: String) async throws -> Data {
    Data([simulator.battery()])
  }

  // RecordersHotspot

  func join(access: RecordersHotspotAccess) async throws {
    var dumped = ""
    dump(access, to: &dumped)
    lock.withLock { printedAccess = "\(access) \(dumped)" }
    if !simulator.join(ssid: access.ssid(), password: access.password()) {
      throw RecordersPlatformError.Failed(reason: "wrong password")
    }
  }

  func leave() async throws {
    simulator.leave()
  }
}
