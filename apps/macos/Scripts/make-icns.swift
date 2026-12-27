import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

func fail(_ message: String) -> Never {
	FileHandle.standardError.write(Data("error: \(message)\n".utf8))
	exit(1)
}

let arguments = Array(CommandLine.arguments.dropFirst())
guard arguments.count == 2 else {
	FileHandle.standardError.write(Data("usage: make-icns.swift <input.png> <output.icns>\n".utf8))
	exit(1)
}

let inputURL = URL(fileURLWithPath: arguments[0])
let outputURL = URL(fileURLWithPath: arguments[1])

guard
	let source = CGImageSourceCreateWithURL(inputURL as CFURL, nil),
	let sourceImage = CGImageSourceCreateImageAtIndex(source, 0, nil)
else {
	fail("cannot read image at \(inputURL.path)")
}

guard sourceImage.width == sourceImage.height, sourceImage.width >= 1024 else {
	fail(
		"expected a square icon of at least 1024x1024 pixels, got \(sourceImage.width)x\(sourceImage.height)"
	)
}

let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()

func renderPNG(size: Int) -> Data {
	guard
		let context = CGContext(
			data: nil,
			width: size,
			height: size,
			bitsPerComponent: 8,
			bytesPerRow: 0,
			space: colorSpace,
			bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
		)
	else {
		fail("cannot create drawing context for \(size)x\(size)")
	}

	context.interpolationQuality = .high
	context.draw(sourceImage, in: CGRect(x: 0, y: 0, width: size, height: size))

	guard let resized = context.makeImage() else {
		fail("cannot render \(size)x\(size) icon image")
	}

	let buffer = NSMutableData()
	guard
		let destination = CGImageDestinationCreateWithData(
			buffer as CFMutableData,
			UTType.png.identifier as CFString,
			1,
			nil
		)
	else {
		fail("cannot create PNG encoder for \(size)x\(size)")
	}
	CGImageDestinationAddImage(destination, resized, nil)
	guard CGImageDestinationFinalize(destination) else {
		fail("cannot encode \(size)x\(size) PNG")
	}
	return buffer as Data
}

// Assemble standard macOS PNG-backed `.icns` chunks directly instead of calling
// `iconutil`, which requires LaunchServices and fails in sandboxed environments.
let chunkSpec: [(tag: String, pixels: Int)] = [
	("icp4", 16),
	("ic11", 32),
	("icp5", 32),
	("ic12", 64),
	("ic07", 128),
	("ic13", 256),
	("ic08", 256),
	("ic14", 512),
	("ic09", 512),
	("ic10", 1024),
]

var pngBySize: [Int: Data] = [:]
for size in Set(chunkSpec.map(\.pixels)).sorted() {
	pngBySize[size] = renderPNG(size: size)
}

var body = Data()
for entry in chunkSpec {
	guard let payload = pngBySize[entry.pixels] else { continue }
	body.append(contentsOf: entry.tag.utf8)
	var chunkLength = UInt32(8 + payload.count).bigEndian
	withUnsafeBytes(of: &chunkLength) { body.append(contentsOf: $0) }
	body.append(payload)
}

var icns = Data()
icns.append(contentsOf: "icns".utf8)
var totalLength = UInt32(8 + body.count).bigEndian
withUnsafeBytes(of: &totalLength) { icns.append(contentsOf: $0) }
icns.append(body)

// Write to a sibling temp file and rename so partial outputs are never left
// behind and Foundation's `.atomic` never reaches into Darwin's user temp dir.
let tempURL = outputURL.deletingLastPathComponent().appendingPathComponent(
	".\(outputURL.lastPathComponent).\(ProcessInfo.processInfo.processIdentifier).tmp"
)
do {
	try icns.write(to: tempURL)
	if rename(tempURL.path, outputURL.path) != 0 {
		let code = errno
		try? FileManager.default.removeItem(at: tempURL)
		fail("cannot move \(tempURL.path) to \(outputURL.path): \(String(cString: strerror(code)))")
	}
} catch {
	try? FileManager.default.removeItem(at: tempURL)
	fail("cannot write \(outputURL.path): \(error.localizedDescription)")
}
