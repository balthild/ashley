// swift-tools-version: 6.0
import Foundation
import PackageDescription

// The Rust archive is passed by absolute path: SwiftPM resolves relative linker
// search paths against a working directory that the build system chooses, and
// `#filePath` is the only anchor that stays correct for every invocation.
let rustLibraryDirectory =
	URL(fileURLWithPath: #filePath)
	.deletingLastPathComponent()
	.appendingPathComponent("build/lib")
	.path

let package = Package(
	name: "Ashley",
	platforms: [.macOS(.v15)],
	products: [
		.executable(name: "Ashley", targets: ["Ashley"])
	],
	targets: [
		.systemLibrary(name: "CAshley", path: "src/CAshley"),
		.target(
			name: "AshleyBridge",
			dependencies: ["CAshley"],
			path: "src/Bridge",
			linkerSettings: [.unsafeFlags(["-L", rustLibraryDirectory])]
		),
		.executableTarget(
			name: "Ashley",
			dependencies: ["AshleyBridge"],
			path: "src/Ashley"
		),
	]
)
