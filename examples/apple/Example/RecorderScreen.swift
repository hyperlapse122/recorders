import RecorderKit
import SwiftUI

struct RecorderScreen: View {
  let model: RecorderModel
  @State private var deleting: RecordersRecording?

  var body: some View {
    List {
      MessagesSection(model: model)
      if let connected = model.connected {
        recorder(connected)
      } else {
        recorders
      }
    }
    .navigationTitle("Recorders example")
    .alert("Delete from the recorder?", isPresented: isDeleting, presenting: deleting) { recording in
      Button("Delete", role: .destructive) { model.delete(recording) }
      Button("Keep", role: .cancel) {}
    } message: { recording in
      Text("\(recording.id) is deleted from the recorder. The copy on this device stays.")
    }
  }

  private var isFree: Bool { model.activity == nil }

  private var isDeleting: Binding<Bool> {
    Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } })
  }

  private var recorders: some View {
    Section {
      Button("Scan", action: model.scan).disabled(!isFree)
      if let found = model.found {
        if found.isEmpty, isFree {
          Text("No recorder found. Wake the recorder, keep it close, and scan again.")
        }
        ForEach(found, id: \.advertisement.peripheral) { recorder in
          VStack(alignment: .leading, spacing: 8) {
            Text(recorder.model).font(.headline)
            Text(recorder.serial).foregroundStyle(.secondary)
            Button("Connect") { model.connect(recorder) }.disabled(!isFree)
          }
          .buttonStyle(.bordered)
        }
      }
    }
  }

  @ViewBuilder
  private func recorder(_ connected: RecorderModel.Connected) -> some View {
    Section(connected.status.name ?? connected.name) {
      Text(phase(connected.status.phase))
      if let battery = connected.status.battery {
        Text("Battery \(Int(battery.percent))%")
      }
      Button(connected.status.phase == .idle ? "Start recording" : "Stop recording", action: model.startOrStop)
      Button("Refresh", action: model.refresh)
      Button("Disconnect", action: model.disconnect)
    }
    .disabled(!isFree)

    Section("Recordings") {
      if connected.recordings.isEmpty { Text("No recordings on the recorder") }
      ForEach(connected.recordings, id: \.id) { recording in
        VStack(alignment: .leading, spacing: 8) {
          Text(recording.id).font(.headline)
          Text(details(recording)).foregroundStyle(.secondary)
          if let progress = model.progress, progress.id == recording.id {
            ProgressView(value: progress.fraction)
              .accessibilityLabel("Downloading")
            Button("Cancel", action: model.cancelDownload)
          } else if connected.copies[recording] != nil {
            Text("Downloaded and verified")
            Button("Delete from recorder", role: .destructive) { deleting = recording }.disabled(!isFree)
          } else {
            Button("Download") { model.download(recording) }.disabled(!isFree)
          }
        }
        .buttonStyle(.bordered)
      }
    }
  }

  private func phase(_ phase: RecordersPhase) -> LocalizedStringKey {
    switch phase {
    case .idle: "Not recording"
    case .recording: "Recording"
    case .paused: "Paused"
    }
  }

  private func details(_ recording: RecordersRecording) -> String {
    let duration = recording.duration.map {
      Duration.seconds($0).formatted(.time(pattern: .minuteSecond))
    }
    return [
      recording.startedAt.formatted(date: .abbreviated, time: .shortened), duration,
      Int64(recording.bytes).formatted(.byteCount(style: .file)),
    ].compactMap { $0 }.joined(separator: ", ")
  }
}

private struct MessagesSection: View {
  let model: RecorderModel

  var body: some View {
    if hasContent {
      Section {
        if model.activity == .scanning { ProgressView("Looking for recorders") }
        if model.activity == .connecting { ProgressView("Connecting") }
        if let error = model.error {
          Text(message(error)).foregroundStyle(.red)
          #if os(iOS)
            if case RecordersRecorderError.PermissionDenied = error,
              let settings = URL(string: UIApplication.openSettingsURLString)
            {
              Link("Open Settings", destination: settings)
            }
          #endif
        }
        if let reason = model.networkNotRestored {
          Text("This device may be offline. Its Wi-Fi network was not restored: \(reason)")
        }
      }
    }
  }

  private var hasContent: Bool {
    model.activity == .scanning || model.activity == .connecting || model.error != nil
      || model.networkNotRestored != nil
  }

  private func message(_ error: any Error) -> LocalizedStringKey {
    switch error as? RecordersRecorderError {
    case .PermissionDenied(let reason): "Allow access in Settings, and scan again. Missing: \(reason)"
    case .Disconnected: "The recorder disconnected. Scan again."
    case .NoReply: "The recorder did not reply. Scan again."
    case .Unauthorized: "The recorder rejected the credentials."
    case .NotRegistered: "This recorder has no owner yet. Set it up first."
    case .Busy: "The recorder is busy. Try again in a moment."
    case .CopyChanged: "The copy on this device changed. Nothing was deleted. Download it again."
    case .RecordingChanged: "The recording changed. Refresh the list."
    case .UnknownOutcome: "The recorder did not confirm the deletion. Connect again and check the list."
    case .Platform(let reason): "It did not work: \(reason)"
    default: "It did not work: \(error.localizedDescription)"
    }
  }
}
