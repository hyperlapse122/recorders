// swift-tools-version: 6.0
import PackageDescription

// `../build-bindings.sh` creates the binary target and `Sources/RecorderKit/Generated`.
let package = Package(
  name: "RecorderKit",
  platforms: [.iOS(.v17), .macOS(.v14)],
  products: [.library(name: "RecorderKit", targets: ["RecorderKit"])],
  targets: [
    .binaryTarget(name: "AppBindings", path: "Generated/AppBindings.xcframework"),
    .target(name: "RecorderKit", dependencies: ["AppBindings"]),
    .testTarget(name: "RecorderKitTests", dependencies: ["RecorderKit"]),
  ],
  swiftLanguageModes: [.v6]
)
