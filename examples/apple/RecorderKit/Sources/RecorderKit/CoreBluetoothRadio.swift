import CoreBluetooth

/// Finds recorders with CoreBluetooth. Use one instance per process.
///
/// iOS asks the user for permission at the first call, not at `init`.
@BluetoothActor
public final class CoreBluetoothRadio: NSObject, RecordersBluetooth {
  private final class Scan {
    let finished = Answer<Void>()
    var found: [UUID: RecordersAdvertisement] = [:]
  }

  /// How long to wait until CoreBluetooth confirms that a link closed.
  private let closeLimit: Duration

  private let makeCentral: @BluetoothActor (CoreBluetoothRadio) -> any Central
  private var central: (any Central)?
  private var stateChanged = Answer<Void>()
  /// CoreBluetooth forgets a peripheral that nobody retains.
  private var known: [UUID: any Peer] = [:]
  private var scans: [ObjectIdentifier: Scan] = [:]
  private var links: [UUID: CoreBluetoothPeripheral] = [:]
  private var closing: [UUID: Answer<Void>] = [:]

  public nonisolated convenience override init() {
    self.init { radio in
      // The application shows its own message when Bluetooth is off.
      let options = [CBCentralManagerOptionShowPowerAlertKey: false]
      return CBCentralManager(delegate: radio, queue: BluetoothActor.shared.queue, options: options)
    }
  }

  nonisolated init(
    closeLimit: Duration = .seconds(3), makeCentral: @escaping @BluetoothActor (CoreBluetoothRadio) -> any Central
  ) {
    self.closeLimit = closeLimit
    self.makeCentral = makeCentral
    super.init()
  }

  /// Ignores `services`: not every recorder advertises one, and a scan in the
  /// foreground needs no filter.
  public func scan(services: [String], duration: TimeInterval) async throws -> [RecordersAdvertisement] {
    let central = try await ready()
    let scan = Scan()
    scans[ObjectIdentifier(scan)] = scan
    if scans.count == 1 {
      // Without duplicates, an advertisement whose name comes later stays unnamed.
      central.scanForPeripherals(
        withServices: nil, options: [CBCentralManagerScanOptionAllowDuplicatesKey: true])
    }
    let timer = Task {
      try await Task.sleep(for: .seconds(duration))
      scan.finished.succeed()
    }
    defer {
      timer.cancel()
      scans[ObjectIdentifier(scan)] = nil
      if scans.isEmpty, central.state == .poweredOn { central.stopScan() }
    }
    try await scan.finished.value()
    return Array(scan.found.values)
  }

  public nonisolated func peripheral(peripheral: String) throws -> any RecordersPeripheral {
    guard let id = UUID(uuidString: peripheral) else {
      throw RecordersPlatformError.Failed(reason: "unknown peripheral")
    }
    return CoreBluetoothPeripheral(id: id, radio: self)
  }

  /// Waits until CoreBluetooth reports its state, or until the user answered.
  private func ready() async throws -> any Central {
    let central = self.central ?? makeCentral(self)
    self.central = central
    while central.state != .poweredOn {
      if let problem = problem(central.state) { throw problem }
      try await stateChanged.value()
    }
    return central
  }

  private func problem(_ state: CBManagerState) -> RecordersPlatformError? {
    switch state {
    case .unauthorized: .PermissionDenied(reason: "Bluetooth")
    case .poweredOff: .Failed(reason: "Bluetooth is off")
    case .unsupported: .Failed(reason: "this device has no Bluetooth LE")
    default: nil
    }
  }

  // For the links

  /// Starts to connect. A new link must wait for the end of the previous one.
  func open(_ link: CoreBluetoothPeripheral) async throws -> any Peer {
    let central = try await ready()
    try await closed(link.id)
    guard links[link.id] == nil else {
      throw RecordersPlatformError.Failed(reason: "this recorder is already connected")
    }
    guard let peer = known[link.id] ?? central.peer(id: link.id) else {
      throw RecordersPlatformError.Failed(reason: "unknown peripheral")
    }
    try link.checkOpen()
    known[link.id] = peer
    links[link.id] = link
    peer.delegate = link
    central.connect(peer)
    return peer
  }

  func close(_ link: CoreBluetoothPeripheral) {
    guard links[link.id] === link else { return }
    links[link.id] = nil
    guard let peer = known[link.id] else { return }
    peer.delegate = nil
    guard let central, central.state == .poweredOn, peer.state != .disconnected else { return }
    let closed = Answer<Void>()
    closing[link.id] = closed
    central.cancelConnection(peer)
    Task {
      try? await Task.sleep(for: closeLimit)
      closed.succeed()
      if closing[link.id] === closed { closing[link.id] = nil }
    }
  }

  /// Waits until CoreBluetooth closed the previous link.
  func closed(_ id: UUID) async throws {
    try await closing[id]?.value()
  }

  // For the delegate, and for tests

  func stateDidChange() {
    guard let central else { return }
    if central.state != .poweredOn {
      // The peripherals are invalid from now on, and no other callback follows.
      let problem = problem(central.state) ?? .Failed(reason: "Bluetooth restarted")
      known = [:]
      closing.values.forEach { $0.succeed() }
      closing = [:]
      scans.values.forEach { $0.finished.complete(.failure(problem)) }
      links.values.forEach { $0.end(problem) }
    }
    let changed = stateChanged
    stateChanged = Answer()
    changed.succeed()
  }

  func didDiscover(_ peer: any Peer, name: String?, manufacturerData: Data?, rssi: Int) {
    known[peer.identifier] = peer
    for scan in scans.values {
      // The name and the manufacturer data can come in different packets.
      let earlier = scan.found[peer.identifier]
      scan.found[peer.identifier] = RecordersAdvertisement(
        peripheral: peer.identifier.uuidString,
        name: name ?? earlier?.name,
        manufacturerData: manufacturerData.flatMap(Self.section).map { [$0] }
          ?? earlier?.manufacturerData ?? [],
        // 127 means that the strength is not available.
        rssi: rssi == 127 ? earlier?.rssi : Int16(clamping: rssi))
    }
  }

  /// CoreBluetooth leaves the company identifier in front of the data.
  private static func section(_ bytes: Data) -> RecordersManufacturerData? {
    guard bytes.count >= 2 else { return nil }
    let company = UInt16(bytes[bytes.startIndex]) | UInt16(bytes[bytes.startIndex + 1]) << 8
    return RecordersManufacturerData(company: company, data: Data(bytes.dropFirst(2)))
  }

  func didConnect(_ peer: any Peer) {
    if let link = links[peer.identifier] {
      link.didConnect(peer)
    } else {
      // Connected after the attempt was abandoned.
      central?.cancelConnection(peer)
    }
  }

  func didDisconnect(_ peer: any Peer, problem: RecordersPlatformError) {
    if let closed = closing.removeValue(forKey: peer.identifier) {
      closed.succeed()
    } else {
      links[peer.identifier]?.end(problem)
    }
  }
}

extension CoreBluetoothRadio: @preconcurrency CBCentralManagerDelegate {
  public func centralManagerDidUpdateState(_ central: CBCentralManager) {
    stateDidChange()
  }

  public func centralManager(
    _ central: CBCentralManager, didDiscover peripheral: CBPeripheral,
    advertisementData: [String: Any], rssi RSSI: NSNumber
  ) {
    didDiscover(
      peripheral,
      name: advertisementData[CBAdvertisementDataLocalNameKey] as? String ?? peripheral.name,
      manufacturerData: advertisementData[CBAdvertisementDataManufacturerDataKey] as? Data,
      rssi: RSSI.intValue)
  }

  public func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
    didConnect(peripheral)
  }

  public func centralManager(
    _ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: (any Error)?
  ) {
    let reason = error?.localizedDescription ?? "the recorder refused the connection"
    didDisconnect(peripheral, problem: .Failed(reason: reason))
  }

  public func centralManager(
    _ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: (any Error)?
  ) {
    didDisconnect(peripheral, problem: .Disconnected)
  }
}
