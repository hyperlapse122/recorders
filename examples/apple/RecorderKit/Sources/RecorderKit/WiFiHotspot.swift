import Foundation

/// Joins a recorder's Wi-Fi network. Use one instance per process.
///
/// iOS asks the user each time. The application needs the Hotspot Configuration
/// entitlement, and a description for the use of the local network.
public actor WiFiHotspot: RecordersHotspot {
  private final class Joining {
    let ssid: String
    /// The application may remove only what it added.
    var isSaved = false
    var task: Task<Void, any Error>?

    init(ssid: String) { self.ssid = ssid }
  }

  /// iOS looks for the network once, when the configuration is applied. A
  /// recorder needs this long to turn its network on.
  static let networkStart = Duration.seconds(3)
  static let addressInterval = Duration.milliseconds(250)
  static let addressChecks = 32

  private let settings: any WiFiSettings
  private let sleep: @Sendable (Duration) async throws -> Void
  private var current: Joining?

  init(settings: any WiFiSettings, sleep: @escaping @Sendable (Duration) async throws -> Void) {
    self.settings = settings
    self.sleep = sleep
  }

  public func join(access: RecordersHotspotAccess) async throws {
    try await join(ssid: access.ssid(), password: access.password())
  }

  func join(ssid: String, password: String) async throws {
    guard current == nil else {
      throw RecordersPlatformError.Failed(reason: "another recorder's network is in use")
    }
    let joining = Joining(ssid: ssid)
    current = joining
    // Its own task, because iOS answers a request also after it was cancelled,
    // and the configuration that it then saved must be removed.
    let task = Task {
      do {
        try await run(joining, password: password)
        try Task.checkCancellation()
      } catch {
        release(joining)
        throw error
      }
    }
    joining.task = task
    try await withTaskCancellationHandler {
      try await task.value
    } onCancel: {
      task.cancel()
    }
  }

  public func leave() async throws {
    guard let joining = current else { return }
    joining.task?.cancel()
    _ = await joining.task?.result
    release(joining)
  }

  private func run(_ joining: Joining, password: String) async throws {
    guard !settings.sharesConnection() else {
      throw RecordersPlatformError.Failed(reason: "Personal Hotspot is on")
    }
    let previous = settings.address()
    try await sleep(Self.networkStart)
    while true {
      try Task.checkCancellation()
      if try await settings.apply(ssid: joining.ssid, password: password) == .alreadyJoined { return }
      joining.isSaved = true
      // iOS reports success when it saved the configuration, even if it did not
      // join. A new address shows that it did.
      for _ in 0..<Self.addressChecks {
        if let address = settings.address(), address != previous { return }
        try await sleep(Self.addressInterval)
      }
      // Asks again. If the recorder gave out the same address as the previous
      // network, iOS now answers that it is already joined.
    }
  }

  private func release(_ joining: Joining) {
    guard current === joining else { return }
    current = nil
    if joining.isSaved { settings.remove(ssid: joining.ssid) }
  }
}

enum WiFiAnswer { case saved, alreadyJoined }

/// The parts of the system in use. Tests replace them.
protocol WiFiSettings: Sendable {
  func apply(ssid: String, password: String) async throws -> WiFiAnswer
  func remove(ssid: String)
  /// The IPv4 address on Wi-Fi.
  func address() -> UInt32?
  /// Whether Personal Hotspot was detected. `false` does not prove that it is off.
  func sharesConnection() -> Bool
}

#if os(iOS)
  import NetworkExtension

  extension WiFiHotspot {
    public init() {
      self.init(settings: SystemWiFiSettings(), sleep: { try await Task.sleep(for: $0) })
    }
  }

  private struct SystemWiFiSettings: WiFiSettings {
    func apply(ssid: String, password: String) async throws -> WiFiAnswer {
      let configuration =
        password.isEmpty
        ? NEHotspotConfiguration(ssid: ssid)
        : NEHotspotConfiguration(ssid: ssid, passphrase: password, isWEP: false)
      configuration.joinOnce = true
      do {
        try await NEHotspotConfigurationManager.shared.apply(configuration)
        return .saved
      } catch {
        let problem = error as NSError
        let isOurs = problem.domain == NEHotspotConfigurationErrorDomain
        switch isOurs ? NEHotspotConfigurationError(rawValue: problem.code) : nil {
        case .alreadyAssociated: return .alreadyJoined
        case .userDenied, .systemDenied, .applicationIsNotInForeground:
          throw RecordersPlatformError.PermissionDenied(reason: "the recorder's Wi-Fi network")
        default: throw RecordersPlatformError.Failed(reason: problem.localizedDescription)
        }
      }
    }

    func remove(ssid: String) {
      NEHotspotConfigurationManager.shared.removeConfiguration(forSSID: ssid)
    }

    func address() -> UInt32? {
      // 169.254 is link-local: the network gave out no address yet.
      ipv4Addresses().first { $0.interface == "en0" && $0.value >> 16 != 0xA9FE }?.value
    }

    /// iOS has no known public API for this. Personal Hotspot uses 172.20.10.0/28
    /// on a bridge. On en0, that range means that the phone joined another
    /// phone's hotspot.
    func sharesConnection() -> Bool {
      ipv4Addresses().contains { $0.interface.hasPrefix("bridge") && $0.value >> 4 == 0xAC14_0A00 >> 4 }
    }

    private func ipv4Addresses() -> [(interface: String, value: UInt32)] {
      var list: UnsafeMutablePointer<ifaddrs>?
      guard getifaddrs(&list) == 0 else { return [] }
      defer { freeifaddrs(list) }
      var addresses: [(interface: String, value: UInt32)] = []
      for interface in sequence(first: list, next: { $0?.pointee.ifa_next }) {
        guard let interface = interface?.pointee else { break }
        guard let address = interface.ifa_addr, address.pointee.sa_family == sa_family_t(AF_INET)
        else { continue }
        let value = address.withMemoryRebound(to: sockaddr_in.self, capacity: 1) {
          UInt32(bigEndian: $0.pointee.sin_addr.s_addr)
        }
        addresses.append((String(cString: interface.ifa_name), value))
      }
      return addresses
    }
  }
#endif
