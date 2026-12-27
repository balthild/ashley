import CoreGraphics
import Foundation

func fail(_ message: String) -> Never {
	FileHandle.standardError.write(Data("error: \(message)\n".utf8))
	exit(1)
}

let arguments = Array(CommandLine.arguments.dropFirst())
guard arguments.count == 2 || arguments.count == 3 else {
	FileHandle.standardError.write(
		Data("usage: make-status-icon.swift <input.svg> <output.pdf> [point-size]\n".utf8)
	)
	exit(1)
}

let inputURL = URL(fileURLWithPath: arguments[0])
let outputURL = URL(fileURLWithPath: arguments[1])
let explicitHeight: CGFloat?
if arguments.count == 3 {
	guard let parsed = Double(arguments[2]), parsed > 0 else {
		fail("invalid point size: \(arguments[2])")
	}
	explicitHeight = CGFloat(parsed)
} else {
	explicitHeight = nil
}

struct SVGPathElement {
	let data: String
	let evenOdd: Bool
}

final class SVGDocumentParser: NSObject, XMLParserDelegate {
	var viewBox: CGRect?
	var width: CGFloat?
	var height: CGFloat?
	var paths: [SVGPathElement] = []
	var parseErrorMessage: String?

	func parser(
		_ parser: XMLParser,
		didStartElement elementName: String,
		namespaceURI: String?,
		qualifiedName qName: String?,
		attributes attributeDict: [String: String]
	) {
		switch elementName {
		case "svg":
			if let vb = attributeDict["viewBox"] {
				let nums =
					vb
					.split(whereSeparator: { $0 == " " || $0 == "," || $0 == "\t" || $0 == "\n" })
					.compactMap { Double($0) }
				if nums.count == 4 {
					viewBox = CGRect(x: nums[0], y: nums[1], width: nums[2], height: nums[3])
				}
			}
			if let w = attributeDict["width"].flatMap(Self.parseLength) {
				width = w
			}
			if let h = attributeDict["height"].flatMap(Self.parseLength) {
				height = h
			}
		case "path":
			if let transform = attributeDict["transform"], !transform.isEmpty {
				parseErrorMessage = "unsupported transform attribute on <path>: \(transform)"
				parser.abortParsing()
				return
			}
			let fill = attributeDict["fill"]?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
			if fill == "none" {
				return
			}
			guard let d = attributeDict["d"], !d.isEmpty else { return }
			let evenOdd =
				attributeDict["fill-rule"]?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
				== "evenodd"
			paths.append(SVGPathElement(data: d, evenOdd: evenOdd))
		case "g":
			if let transform = attributeDict["transform"], !transform.isEmpty {
				parseErrorMessage = "unsupported transform attribute on <g>: \(transform)"
				parser.abortParsing()
				return
			}
		default:
			break
		}
	}

	private static func parseLength(_ raw: String) -> CGFloat? {
		let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
			.replacingOccurrences(of: "px", with: "")
		return Double(trimmed).map { CGFloat($0) }
	}
}

let tokenRegex = try! NSRegularExpression(
	pattern: #"[A-Za-z]|[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?"#
)

func parsePathData(_ d: String) -> CGPath {
	let ns = d as NSString
	let matches = tokenRegex.matches(in: d, range: NSRange(location: 0, length: ns.length))
	let tokens = matches.map { ns.substring(with: $0.range) }

	let path = CGMutablePath()
	var index = 0
	var command: Character = " "
	var current = CGPoint.zero
	var subpathStart = CGPoint.zero
	var lastCubicControl: CGPoint?
	var lastQuadraticControl: CGPoint?

	func nextNumber() -> CGFloat {
		guard index < tokens.count, let value = Double(tokens[index]) else {
			fail("malformed SVG path data near token index \(index)")
		}
		index += 1
		return CGFloat(value)
	}

	while index < tokens.count {
		let token = tokens[index]
		if token.count == 1, let ch = token.first, ch.isLetter {
			command = ch
			index += 1
			if command == "Z" || command == "z" {
				path.closeSubpath()
				current = subpathStart
				lastCubicControl = nil
				lastQuadraticControl = nil
			}
			continue
		}

		switch command {
		case "M", "m":
			let relative = (command == "m")
			let x = nextNumber() + (relative ? current.x : 0)
			let y = nextNumber() + (relative ? current.y : 0)
			let point = CGPoint(x: x, y: y)
			path.move(to: point)
			current = point
			subpathStart = point
			lastCubicControl = nil
			lastQuadraticControl = nil
			command = relative ? "l" : "L"

		case "L", "l":
			let relative = (command == "l")
			let x = nextNumber() + (relative ? current.x : 0)
			let y = nextNumber() + (relative ? current.y : 0)
			let point = CGPoint(x: x, y: y)
			path.addLine(to: point)
			current = point
			lastCubicControl = nil
			lastQuadraticControl = nil

		case "H", "h":
			let relative = (command == "h")
			let x = nextNumber() + (relative ? current.x : 0)
			let point = CGPoint(x: x, y: current.y)
			path.addLine(to: point)
			current = point
			lastCubicControl = nil
			lastQuadraticControl = nil

		case "V", "v":
			let relative = (command == "v")
			let y = nextNumber() + (relative ? current.y : 0)
			let point = CGPoint(x: current.x, y: y)
			path.addLine(to: point)
			current = point
			lastCubicControl = nil
			lastQuadraticControl = nil

		case "C", "c":
			let relative = (command == "c")
			let dx = relative ? current.x : 0
			let dy = relative ? current.y : 0
			let c1 = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			let c2 = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			let end = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			path.addCurve(to: end, control1: c1, control2: c2)
			current = end
			lastCubicControl = c2
			lastQuadraticControl = nil

		case "S", "s":
			let relative = (command == "s")
			let dx = relative ? current.x : 0
			let dy = relative ? current.y : 0
			let c1: CGPoint
			if let prev = lastCubicControl {
				c1 = CGPoint(x: 2 * current.x - prev.x, y: 2 * current.y - prev.y)
			} else {
				c1 = current
			}
			let c2 = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			let end = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			path.addCurve(to: end, control1: c1, control2: c2)
			current = end
			lastCubicControl = c2
			lastQuadraticControl = nil

		case "Q", "q":
			let relative = (command == "q")
			let dx = relative ? current.x : 0
			let dy = relative ? current.y : 0
			let c = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			let end = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			path.addQuadCurve(to: end, control: c)
			current = end
			lastQuadraticControl = c
			lastCubicControl = nil

		case "T", "t":
			let relative = (command == "t")
			let dx = relative ? current.x : 0
			let dy = relative ? current.y : 0
			let c: CGPoint
			if let prev = lastQuadraticControl {
				c = CGPoint(x: 2 * current.x - prev.x, y: 2 * current.y - prev.y)
			} else {
				c = current
			}
			let end = CGPoint(x: nextNumber() + dx, y: nextNumber() + dy)
			path.addQuadCurve(to: end, control: c)
			current = end
			lastQuadraticControl = c
			lastCubicControl = nil

		default:
			fail("unsupported SVG path command '\(command)'")
		}
	}

	return path
}

guard let svgData = try? Data(contentsOf: inputURL) else {
	fail("cannot read \(inputURL.path)")
}

let delegate = SVGDocumentParser()
let xmlParser = XMLParser(data: svgData)
xmlParser.delegate = delegate
if !xmlParser.parse() {
	if let custom = delegate.parseErrorMessage {
		fail(custom)
	}
	fail(
		"cannot parse SVG \(inputURL.path): \(xmlParser.parserError?.localizedDescription ?? "unknown error")"
	)
}

let viewBox: CGRect
if let vb = delegate.viewBox, vb.width > 0, vb.height > 0 {
	viewBox = vb
} else if let w = delegate.width, let h = delegate.height, w > 0, h > 0 {
	viewBox = CGRect(x: 0, y: 0, width: w, height: h)
} else {
	fail("SVG \(inputURL.path) is missing a valid viewBox or width/height")
}

guard !delegate.paths.isEmpty else {
	fail("SVG \(inputURL.path) contains no fillable <path> elements")
}

let compiledPaths = delegate.paths.map { (path: parsePathData($0.data), evenOdd: $0.evenOdd) }

var artworkBounds = CGRect.null
for item in compiledPaths {
	artworkBounds = artworkBounds.union(item.path.boundingBoxOfPath)
}
guard !artworkBounds.isNull, artworkBounds.width > 0, artworkBounds.height > 0 else {
	fail("SVG \(inputURL.path) has empty path bounds")
}

// Preserve 1:1 SVG units when `viewBox` height already fits within macOS's
// 22 pt menu bar thickness (clamping larger canvases down to 22 pt unless an
// explicit height is passed), and trim excess horizontal whitespace so
// `NSStatusItem.variableLength` matches system icon spacing and highlight width.
let targetHeight = explicitHeight ?? min(viewBox.height, 22)
let scale = targetHeight / viewBox.height
let targetWidth = min(viewBox.width * scale, ceil(artworkBounds.width * scale + 1.0))
var mediaBox = CGRect(x: 0, y: 0, width: targetWidth, height: targetHeight)

let pdfBuffer = NSMutableData()
guard
	let consumer = CGDataConsumer(data: pdfBuffer as CFMutableData),
	let pdfContext = CGContext(consumer: consumer, mediaBox: &mediaBox, nil)
else {
	fail("cannot create PDF graphics context")
}

pdfContext.beginPDFPage(nil)
// Flip Y so SVG's top-left origin maps onto PDF's bottom-left origin, and center
// the artwork horizontally inside the trimmed media box.
pdfContext.translateBy(x: targetWidth / 2, y: targetHeight)
pdfContext.scaleBy(x: scale, y: -scale)
pdfContext.translateBy(x: -artworkBounds.midX, y: -viewBox.minY)
pdfContext.setFillColor(CGColor(gray: 0, alpha: 1))

for item in compiledPaths {
	pdfContext.addPath(item.path)
	pdfContext.fillPath(using: item.evenOdd ? .evenOdd : .winding)
}

pdfContext.endPDFPage()
pdfContext.closePDF()

let tempURL = outputURL.deletingLastPathComponent().appendingPathComponent(
	".\(outputURL.lastPathComponent).\(ProcessInfo.processInfo.processIdentifier).tmp"
)
do {
	try (pdfBuffer as Data).write(to: tempURL)
	if rename(tempURL.path, outputURL.path) != 0 {
		let code = errno
		try? FileManager.default.removeItem(at: tempURL)
		fail("cannot move \(tempURL.path) to \(outputURL.path): \(String(cString: strerror(code)))")
	}
} catch {
	try? FileManager.default.removeItem(at: tempURL)
	fail("cannot write \(outputURL.path): \(error.localizedDescription)")
}
