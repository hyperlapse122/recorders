import Foundation
import Observation
import RecorderKit

@MainActor
@Observable
final class RecorderModel {
  enum Activity { case scanning, connecting, working, downloading }

  struct Connected {
    let name: String
    var status: RecordersStatus
    var recordings: [RecordersRecording]
    /// The verified copies on this device.
    var copies: [RecordersRecording: RecordersDownload] = [:]
  }

  struct Progress {
    let id: String
    let fraction: Double
  }

  private(set) var activity: Activity?
  /// `nil` before the first scan.
  private(set) var found: [RecordersDiscoveredRecorder]?
  private(set) var connected: Connected?
  private(set) var progress: Progress?
  private(set) var error: (any Error)?
  private(set) var networkNotRestored: String?

  private let client: RecordersRecorderClient
  private var recorder: RecordersRecorder?
  private var download: Task<Void, Never>?

  init() {
    let platform = platform()
    client = RecordersRecorderClient(
      bluetooth: platform.bluetooth, hotspot: platform.hotspot, drivers: drivers())
  }

  func scan() {
    act(.scanning) { [self] in
      found = try await client.discover(duration: 8)
    }
  }

  func connect(_ found: RecordersDiscoveredRecorder) {
    act(.connecting) { [self] in
      // `.register` would make the user the owner of a new recorder. Ask before you use it.
      let recorder = try await client.connect(recorder: found, ifUnregistered: .fail)
      self.recorder = recorder
      Task { await followEvents(of: recorder) }
      connected = Connected(
        name: recorder.model(), status: try await recorder.status(),
        recordings: try await recorder.recordings())
    }
  }

  func disconnect() {
    act(.working) { [self] in await recorder?.disconnect() }
  }

  func startOrStop() {
    act(.working) { [self] in
      guard let recorder else { return }
      let isIdle = connected?.status.phase == .idle
      let phase = isIdle ? try await recorder.start() : try await recorder.stop()
      connected?.status.phase = phase
      try await showRecordings(of: recorder)
    }
  }

  func refresh() {
    act(.working) { [self] in
      guard let recorder else { return }
      let status = try await recorder.status()
      connected?.status = status
      try await showRecordings(of: recorder)
    }
  }

  func download(_ recording: RecordersRecording) {
    download = act(.downloading) { [self] in
      guard let recorder else { return }
      let directory = URL.documentsDirectory.appending(path: "recordings")
      try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
      // UniFFI does not cancel Rust with the task. `cancellable` does.
      let copy = try await recorder.cancellable {
        try await $0.download(recording: recording, directory: directory.path(percentEncoded: false))
      }
      connected?.copies[recording] = copy
      networkNotRestored = copy.networkNotRestored()
    }
  }

  /// Keeps what arrived. The next download continues from there.
  func cancelDownload() {
    download?.cancel()
  }

  /// Deletes the original. The core first checks the copy on this device again.
  func delete(_ recording: RecordersRecording) {
    act(.working) { [self] in
      guard let recorder, let copy = connected?.copies[recording] else { return }
      try await recorder.delete(copy: copy.copy())
      try await showRecordings(of: recorder)
    }
  }

  /// Runs one action at a time, and shows its error.
  @discardableResult
  private func act(_ activity: Activity, _ action: @escaping @MainActor () async throws -> Void) -> Task<Void, Never>? {
    guard self.activity == nil else { return nil }
    self.activity = activity
    error = nil
    networkNotRestored = nil
    return Task {
      do {
        try await action()
      } catch RecordersRecorderError.Cancelled {
        // The user knows.
      } catch {
        self.error = error
      }
      self.activity = nil
      progress = nil
    }
  }

  /// Reads the events in one place until the connection ends.
  private func followEvents(of recorder: RecordersRecorder) async {
    while let event = try? await recorder.nextEvent() {
      switch event {
      case .phaseChanged(let phase): connected?.status.phase = phase
      case .batteryChanged(let battery): connected?.status.battery = battery
      case .downloadProgress(let id, let bytes, let totalBytes):
        // Its last event can come after the download returned.
        guard activity == .downloading else { continue }
        progress = Progress(id: id, fraction: Double(bytes) / Double(max(totalBytes, 1)))
      case .networkNotRestored(let reason): networkNotRestored = reason
      case .deleted, .deleteUnconfirmed, .missed: break
      }
    }
    // The action that was running shows why.
    self.recorder = nil
    connected = nil
    found = nil
  }

  private func showRecordings(of recorder: RecordersRecorder) async throws {
    let recordings = try await recorder.recordings()
    connected?.recordings = recordings
  }
}
