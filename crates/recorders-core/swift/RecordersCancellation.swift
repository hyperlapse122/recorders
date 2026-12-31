// Forwards the cancellation of a Swift `Task` to Rust, which UniFFI does not do.
// Copy this file next to the generated bindings.

extension RecordersRecorder {
  /// Runs `body` with a recorder whose calls stop when the current task is cancelled.
  public func cancellable<T: Sendable>(
    _ body: @Sendable (RecordersRecorder) async throws -> T
  ) async throws -> T {
    let token = RecordersCancelToken()
    let recorder = withCancel(token: token)
    return try await withTaskCancellationHandler {
      try await body(recorder)
    } onCancel: {
      token.cancel()
    }
  }
}

extension RecordersRecorderClient {
  /// Runs `body` with a client whose calls stop when the current task is cancelled.
  public func cancellable<T: Sendable>(
    _ body: @Sendable (RecordersRecorderClient) async throws -> T
  ) async throws -> T {
    let token = RecordersCancelToken()
    let client = withCancel(token: token)
    return try await withTaskCancellationHandler {
      try await body(client)
    } onCancel: {
      token.cancel()
    }
  }
}
