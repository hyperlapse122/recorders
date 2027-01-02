// Drives the toy recorder through the generated Swift bindings.

import Foundation

func check(_ condition: Bool, _ what: String) {
  print(condition ? "ok   \(what)" : "FAIL \(what)")
  if !condition { exit(1) }
}

func failure(_ body: () async throws -> Void) async -> RecordersRecorderError? {
  do {
    try await body()
    return nil
  } catch {
    return error as? RecordersRecorderError
  }
}

func waitForProgress(_ recorder: RecordersRecorder) async throws {
  while true {
    if case .downloadProgress = try await recorder.nextEvent() { return }
  }
}

func emptyDirectory() throws -> String {
  let url = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
  try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
  return url.path()
}

final class Selector: RecordersTransportSelector {
  let air: Air

  init(_ air: Air) { self.air = air }

  func select(recording: RecordersRecording, remainingBytes: UInt64, wifiAvailable: Bool)
    async throws -> RecordersWifiTransport?
  {
    wifiAvailable ? RecordersWifiTransport(hotspot: air) : nil
  }
}

func connect(_ air: Air, wifi: Bool) async throws -> RecordersRecorder {
  let base = RecordersRecorderClient(
    bluetooth: air, hotspot: nil, drivers: [recordersToyDriver(pin: "1234")])
  let client = wifi ? base.withTransportSelector(selector: Selector(air)) : base
  let found = try await client.discover(duration: 0.01)
  return try await client.connect(recorder: found[0], ifUnregistered: .fail)
}

/// Starts a download, cancels its Task after the first bytes, and resumes it.
func cancelAndResume(_ recorder: RecordersRecorder, _ directory: String) async throws
  -> RecordersDownload
{
  let recording = try await recorder.recordings()[0]
  let download = Task {
    try await recorder.cancellable {
      try await $0.download(recording: recording, directory: directory)
    }
  }
  try await waitForProgress(recorder)
  download.cancel()
  let error = await failure { _ = try await download.value }
  check(error == .Cancelled, "cancelling the Task cancels the download")
  let status = try await recorder.status()
  check(status.battery?.percent == 87, "the same session answers afterward")
  return try await recorder.download(recording: recording, directory: directory)
}

func bluetooth() async throws {
  let air = Air(simulator: RecordersToySimulator(registered: true, bytes: 60_000))
  let client = RecordersRecorderClient(bluetooth: air, hotspot: nil, drivers: [])
  air.failNextScan(RecordersPlatformError.PermissionDenied(reason: "Bluetooth is off limits"))
  let denied = await failure { _ = try await client.discover(duration: 0) }
  check(denied == .PermissionDenied(reason: "Bluetooth is off limits"), "a platform error arrives")
  air.failNextScan(RadioIsBroken())
  let broken = await failure { _ = try await client.discover(duration: 0) }
  check(broken == .Platform(reason: "RadioIsBroken()"), "so does any other Swift error")

  let scan = Task { try await client.cancellable { try await $0.discover(duration: 60) } }
  scan.cancel()
  let stopped = await failure { _ = try await scan.value }
  check(stopped == .Cancelled, "cancelling the Task cancels a scan")

  let recorder = try await connect(air, wifi: false)
  check(recorder.serial() == "SN0042", "discover and connect")

  let download = try await cancelAndResume(recorder, try emptyDirectory())
  let size = try Data(contentsOf: URL(filePath: download.copy().path())).count
  let requests = air.simulator.log().filter { $0.hasPrefix("GET") }
  check(size == 60_000 && requests.count == 2, "the download resumes: \(requests)")

  let recordings = try await recorder.recordings()
  let outcomes = try await recorder.downloadAll(
    recordings: recordings, directory: try emptyDirectory())
  let copied = try outcomes.map { try $0.download().copy().recording() }
  check(copied == recordings && copied.count == 3, "one call downloads several recordings")

  let delete = Task {
    try await recorder.cancellable { try await $0.delete(copy: download.copy()) }
  }
  while !air.simulator.log().contains("DELETE r1") { await Task.yield() }
  delete.cancel()
  try await delete.value
  check(!air.simulator.stores(id: "r1"), "a sent delete ignores the cancelled Task and confirms")

  let toy = try recordersToyRecorder(recorder: recorder)
  try await toy.setLight(on: true)
  let spare = try await toy.spareBattery()
  check(air.simulator.light() && spare?.percent == 87, "the device-only features work")

  await recorder.disconnect()
  let gone = await failure { _ = try await recorder.status() }
  if case .Disconnected = gone { check(true, "disconnect ends the session") } else { exit(1) }
}

func wifi() async throws {
  let air = Air(simulator: RecordersToySimulator(registered: true, bytes: 600_000))
  let recorder = try await connect(air, wifi: true)
  let download = try await cancelAndResume(recorder, try emptyDirectory())
  let requests = air.simulator.log().filter { $0.hasPrefix("TCP") }
  check(requests.count == 2, "Wi-Fi transfers use a TCP socket: \(requests)")
  check(download.networkNotRestored() == nil && !air.simulator.hasStation(), "Wi-Fi is restored")
  check(!air.whatPrintShowed.contains("hotspot-secret"), "print hides the Wi-Fi password")
}

try await bluetooth()
try await wifi()
let greeting: Status = status()
check(greeting.text == "unrelated crate says hello", "the unrelated crate shares the module")
print("swift: all checks passed")
