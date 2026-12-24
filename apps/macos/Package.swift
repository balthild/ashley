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
		.systemLibrary(name: "ashley_ffiFFI", path: "build/generated/CAshley"),
		.target(
			name: "AshleyFFI",
			dependencies: ["ashley_ffiFFI"],
			path: "build/generated/AshleyFFI",
			linkerSettings: [
				.unsafeFlags(["-L", rustLibraryDirectory]),
				.linkedLibrary("ashley_ffi"),
				// `libashley_ffi.a` is a staticlib and runs no linker, so Apple
				// frameworks called by `ashley-platform::macos` must be linked here.
				.linkedFramework("CoreFoundation"),
				.linkedFramework("CoreServices"),
				.linkedFramework("CoreGraphics"),
				.linkedFramework("ApplicationServices"),
				.linkedFramework("Carbon"),
				.linkedFramework("DiskArbitration"),
				.linkedFramework("AppKit"),
			]
		),
		.target(
			name: "AshleyBridge",
			dependencies: ["AshleyFFI"]
		),
		.executableTarget(
			name: "Ashley",
			dependencies: ["AshleyBridge"],
			linkerSettings: [
				.linkedFramework("Carbon")
			]
		),
	]
)
