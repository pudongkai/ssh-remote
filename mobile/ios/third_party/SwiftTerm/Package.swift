// swift-tools-version:5.9
// Rewritten for SSHRemote: only the library, only for iOS.

import PackageDescription

let package = Package(
    name: "SwiftTerm",
    platforms: [.iOS(.v16)],
    products: [.library(name: "SwiftTerm", targets: ["SwiftTerm"])],
    targets: [.target(name: "SwiftTerm", exclude: ["Apple/Metal/Shaders.metal"], swiftSettings: [.unsafeFlags(["-suppress-warnings"])])]
)
