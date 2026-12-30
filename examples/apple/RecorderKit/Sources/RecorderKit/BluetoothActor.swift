import CoreBluetooth
import Dispatch

/// Runs all Bluetooth code on the serial queue on which CoreBluetooth calls its
/// delegates, so that nothing needs a lock.
@globalActor
public actor BluetoothActor {
  public static let shared = BluetoothActor()

  nonisolated let queue = DispatchSerialQueue(label: "recorders.bluetooth")

  public nonisolated var unownedExecutor: UnownedSerialExecutor { queue.asUnownedSerialExecutor() }
}

/// Something that happens once, such as an answer from CoreBluetooth.
///
/// A caller that is cancelled stops waiting at once. The answer may still come.
@BluetoothActor
final class Answer<Value: Sendable> {
  private var result: Result<Value, any Error>?
  private var waiting: [UUID: CheckedContinuation<Value, any Error>] = [:]

  /// Only the first call counts.
  func complete(_ result: Result<Value, any Error>) {
    guard self.result == nil else { return }
    self.result = result
    let waiting = self.waiting
    self.waiting = [:]
    waiting.values.forEach { $0.resume(with: result) }
  }

  func value() async throws -> Value {
    if let result { return try result.get() }
    let id = UUID()
    return try await withTaskCancellationHandler {
      try await withCheckedThrowingContinuation { continuation in
        if Task.isCancelled {
          continuation.resume(throwing: CancellationError())
        } else {
          waiting[id] = continuation
        }
      }
    } onCancel: {
      Task { @BluetoothActor in
        waiting.removeValue(forKey: id)?.resume(throwing: CancellationError())
      }
    }
  }
}

extension Answer {
  /// Completes with what a delegate reports.
  func complete(_ value: Value, _ error: (any Error)?) {
    if let error {
      complete(.failure(RecordersPlatformError.Failed(reason: error.localizedDescription)))
    } else {
      complete(.success(value))
    }
  }
}

extension Answer where Value == Void {
  func succeed() { complete(.success(())) }
}

// The parts of CoreBluetooth in use. Tests replace them.

protocol Central: AnyObject {
  var state: CBManagerState { get }
  func scanForPeripherals(withServices services: [CBUUID]?, options: [String: Any]?)
  func stopScan()
  func peer(id: UUID) -> (any Peer)?
  func connect(_ peer: any Peer)
  func cancelConnection(_ peer: any Peer)
}

protocol Peer: AnyObject {
  var identifier: UUID { get }
  var state: CBPeripheralState { get }
  var services: [CBService]? { get }
  var delegate: (any CBPeripheralDelegate)? { get set }
  var canSendWriteWithoutResponse: Bool { get }
  func maximumWriteValueLength(for type: CBCharacteristicWriteType) -> Int
  func discoverServices(_ services: [CBUUID]?)
  func discoverCharacteristics(_ characteristics: [CBUUID]?, for service: CBService)
  func setNotifyValue(_ enabled: Bool, for characteristic: CBCharacteristic)
  func writeValue(_ data: Data, for characteristic: CBCharacteristic, type: CBCharacteristicWriteType)
  func readValue(for characteristic: CBCharacteristic)
}

extension CBPeripheral: Peer {}

extension CBCentralManager: Central {
  func peer(id: UUID) -> (any Peer)? { retrievePeripherals(withIdentifiers: [id]).first }

  func connect(_ peer: any Peer) {
    if let peer = peer as? CBPeripheral { connect(peer, options: nil) }
  }

  func cancelConnection(_ peer: any Peer) {
    if let peer = peer as? CBPeripheral { cancelPeripheralConnection(peer) }
  }
}
