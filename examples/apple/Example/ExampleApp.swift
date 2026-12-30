import SwiftUI

@main
struct ExampleApp: App {
  @State private var model = RecorderModel()

  var body: some Scene {
    WindowGroup {
      NavigationStack {
        RecorderScreen(model: model)
      }
    }
  }
}
