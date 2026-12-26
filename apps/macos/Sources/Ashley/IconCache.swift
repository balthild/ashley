import AppKit
import CryptoKit
import Foundation
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// Resolves opaque `icon_key` strings emitted by `ashley-core` into native
/// `NSImage` assets backed by an in-memory `NSCache` and an on-disk PNG cache.
///
/// Memory hits, SF Symbols, and running-app icons resolve synchronously on
/// `@MainActor`. Filesystem icons (`app:`, `file:`, `volume:`) perform `stat`,
/// disk-cache I/O, CoreGraphics thumbnail rendering, and PNG encoding off the
/// main thread so SwiftUI `body` evaluation never blocks on disk or IconServices.
@MainActor
final class IconCache {
	static let shared = IconCache()

	private static let thumbnailPoints: CGFloat = 64
	private nonisolated static let thumbnailPixels: Int = 128
	private static let appPlaceholderIcon: NSImage =
		NSImage(systemSymbolName: "app", accessibilityDescription: nil) ?? NSImage()
	private static let volumePlaceholderIcon: NSImage =
		NSImage(systemSymbolName: "externaldrive", accessibilityDescription: nil)
		?? appPlaceholderIcon
	private static let filePlaceholderIcon: NSImage =
		NSImage(systemSymbolName: "doc", accessibilityDescription: nil)
		?? appPlaceholderIcon

	private let memoryCache = NSCache<NSString, NSImage>()
	private var cachedAppKeys: Set<String> = []
	private var cachedVolumeKeys: Set<String> = []
	private var inFlightTasks: [String: Task<NSImage, Never>] = [:]
	private var appGeneration: UInt64 = 0
	private var volumeGeneration: UInt64 = 0
	private let diskCacheDirectory: URL

	init(fileManager: FileManager = .default) {
		memoryCache.countLimit = 512

		let cachesDir =
			fileManager.urls(for: .cachesDirectory, in: .userDomainMask).first
			?? fileManager.temporaryDirectory
		self.diskCacheDirectory =
			cachesDir
			.appendingPathComponent("com.balthild.ashley", isDirectory: true)
			.appendingPathComponent("icons", isDirectory: true)
		try? fileManager.createDirectory(at: diskCacheDirectory, withIntermediateDirectories: true)
	}

	/// Returns an immediately available icon without performing disk I/O.
	///
	/// Resolves memory-cache hits, `symbol:` keys, and `pid:` keys synchronously;
	/// returns `nil` for uncached `app:`, `file:`, and `volume:` keys so views can
	/// render a placeholder and hydrate via [`loadIcon(forKey:)`].
	func cachedIcon(forKey key: String) -> NSImage? {
		if let cached = memoryCache.object(forKey: key as NSString) {
			return cached
		}

		if let symbolName = key.stripPrefix("symbol:") {
			let image =
				NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)
				?? fallbackIcon()
			memoryCache.setObject(image, forKey: key as NSString)
			return image
		}

		if let pidText = key.stripPrefix("pid:"), let pid = Int32(pidText) {
			let image = NSRunningApplication(processIdentifier: pid)?.icon ?? fallbackIcon()
			memoryCache.setObject(image, forKey: key as NSString)
			return image
		}

		return nil
	}

	/// Lightweight SF Symbol placeholder shown while an uncached filesystem icon loads.
	func placeholderIcon(forKey key: String) -> NSImage {
		if key.hasPrefix("volume:") {
			return Self.volumePlaceholderIcon
		}
		if key.hasPrefix("file:") {
			return Self.filePlaceholderIcon
		}
		return Self.appPlaceholderIcon
	}

	/// Asynchronously loads and caches an icon for `key`, deduplicating concurrent
	/// requests for the same key.
	func loadIcon(forKey key: String) async -> NSImage {
		if let cached = cachedIcon(forKey: key) {
			return cached
		}
		if let existing = inFlightTasks[key] {
			return await existing.value
		}

		let diskCacheDir = self.diskCacheDirectory
		let isApp = key.hasPrefix("app:")
		let isVolume = key.hasPrefix("volume:")
		let capturedAppGen = self.appGeneration
		let capturedVolumeGen = self.volumeGeneration
		let placeholder = placeholderIcon(forKey: key)

		let task = Task<NSImage, Never> { @MainActor [weak self] in
			let cgImage: CGImage? = await Task.detached(priority: .userInitiated) {
				Self.loadCGImageOffMain(
					forKey: key,
					diskCacheDirectory: diskCacheDir
				)
			}.value

			guard let self else {
				return cgImage.map {
					NSImage(
						cgImage: $0,
						size: NSSize(width: Self.thumbnailPoints, height: Self.thumbnailPoints)
					)
				} ?? placeholder
			}

			self.inFlightTasks.removeValue(forKey: key)

			let image =
				cgImage.map {
					NSImage(
						cgImage: $0,
						size: NSSize(width: Self.thumbnailPoints, height: Self.thumbnailPoints)
					)
				} ?? placeholder

			// Do not repopulate a stale volume or app icon if its catalog changed while loading.
			if isVolume {
				if self.volumeGeneration == capturedVolumeGen {
					self.memoryCache.setObject(image, forKey: key as NSString)
					self.cachedVolumeKeys.insert(key)
				}
			} else if isApp {
				if self.appGeneration == capturedAppGen {
					self.memoryCache.setObject(image, forKey: key as NSString)
					self.cachedAppKeys.insert(key)
				}
			} else {
				self.memoryCache.setObject(image, forKey: key as NSString)
			}
			return image
		}

		inFlightTasks[key] = task
		return await task.value
	}

	/// Clears cached app icons for specific `.app` bundle paths after live directory changes.
	func invalidateApps(paths: [String]) {
		guard !paths.isEmpty else { return }
		appGeneration &+= 1
		for path in paths {
			let key = "app:\(path)"
			memoryCache.removeObject(forKey: key as NSString)
			cachedAppKeys.remove(key)
			inFlightTasks.removeValue(forKey: key)?.cancel()
		}
	}

	/// Clears all cached in-memory app icons (for example, on manual refresh or root/symlink changes).
	func invalidateAllApps() {
		appGeneration &+= 1
		for key in cachedAppKeys {
			memoryCache.removeObject(forKey: key as NSString)
		}
		cachedAppKeys.removeAll(keepingCapacity: true)
		for key in Array(inFlightTasks.keys) where key.hasPrefix("app:") {
			inFlightTasks.removeValue(forKey: key)?.cancel()
		}
	}

	/// Clears cached volume icons when removable disks mount, unmount, or rename.
	func invalidateVolumes() {
		volumeGeneration &+= 1
		for key in cachedVolumeKeys {
			memoryCache.removeObject(forKey: key as NSString)
		}
		cachedVolumeKeys.removeAll(keepingCapacity: true)
		for key in Array(inFlightTasks.keys) where key.hasPrefix("volume:") {
			inFlightTasks.removeValue(forKey: key)?.cancel()
		}
	}

	/// Clears the in-memory cache while preserving on-disk PNG thumbnails.
	func clearMemory() {
		memoryCache.removeAllObjects()
		cachedAppKeys.removeAll(keepingCapacity: true)
		cachedVolumeKeys.removeAll(keepingCapacity: true)
	}

	private func fallbackIcon() -> NSImage {
		Self.appPlaceholderIcon
	}

	// MARK: Off-main-thread loading and encoding

	private nonisolated static func loadCGImageOffMain(
		forKey key: String,
		diskCacheDirectory: URL
	) -> CGImage? {
		if let path = key.stripPrefix("volume:") {
			guard FileManager.default.fileExists(atPath: path) else {
				return nil
			}
			let raw = NSWorkspace.shared.icon(forFile: path)
			return renderThumbnailCGImage(raw, pixelSize: thumbnailPixels)
		}

		if let path = key.stripPrefix("app:") ?? key.stripPrefix("file:") {
			return loadFileCGImage(path: path, diskCacheDirectory: diskCacheDirectory)
		}

		return nil
	}

	private nonisolated static func loadFileCGImage(
		path: String,
		diskCacheDirectory: URL
	) -> CGImage? {
		let cacheURL = diskCacheURL(forPath: path, in: diskCacheDirectory)
		if let diskData = try? Data(contentsOf: cacheURL),
			let decoded = decodeCGImage(from: diskData)
		{
			return decoded
		}

		let raw = NSWorkspace.shared.icon(forFile: path)
		guard let rendered = renderThumbnailCGImage(raw, pixelSize: thumbnailPixels) else {
			return nil
		}
		if let pngData = encodePNG(rendered) {
			try? pngData.write(to: cacheURL, options: .atomic)
		}
		return rendered
	}

	private nonisolated static func diskCacheURL(forPath path: String, in directory: URL) -> URL {
		let mtime =
			(try? FileManager.default.attributesOfItem(atPath: path)[.modificationDate] as? Date)?
			.timeIntervalSince1970 ?? 0
		let fingerprint = "\(path)#\(Int64(mtime))"
		let digest = SHA256.hash(data: Data(fingerprint.utf8))
		let hex = digest.map { String(format: "%02x", $0) }.joined()
		return directory.appendingPathComponent("\(hex).png")
	}

	private nonisolated static func renderThumbnailCGImage(
		_ source: NSImage,
		pixelSize: Int
	) -> CGImage? {
		var proposed = NSRect(x: 0, y: 0, width: pixelSize, height: pixelSize)
		guard let sourceCG = source.cgImage(forProposedRect: &proposed, context: nil, hints: nil)
		else {
			return nil
		}

		let colorSpace = CGColorSpaceCreateDeviceRGB()
		guard
			let ctx = CGContext(
				data: nil,
				width: pixelSize,
				height: pixelSize,
				bitsPerComponent: 8,
				bytesPerRow: 0,
				space: colorSpace,
				bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
			)
		else {
			return sourceCG
		}

		ctx.interpolationQuality = .high
		let srcW = CGFloat(sourceCG.width)
		let srcH = CGFloat(sourceCG.height)
		let dstSize = CGFloat(pixelSize)
		let drawRect: CGRect
		if srcW > 0, srcH > 0 {
			let scale = min(dstSize / srcW, dstSize / srcH)
			let w = srcW * scale
			let h = srcH * scale
			drawRect = CGRect(x: (dstSize - w) * 0.5, y: (dstSize - h) * 0.5, width: w, height: h)
		} else {
			drawRect = CGRect(x: 0, y: 0, width: dstSize, height: dstSize)
		}
		ctx.draw(sourceCG, in: drawRect)
		return ctx.makeImage()
	}

	private nonisolated static func decodeCGImage(from data: Data) -> CGImage? {
		guard let source = CGImageSourceCreateWithData(data as CFData, nil) else {
			return nil
		}
		return CGImageSourceCreateImageAtIndex(source, 0, nil)
	}

	private nonisolated static func encodePNG(_ image: CGImage) -> Data? {
		let data = NSMutableData()
		guard
			let dest = CGImageDestinationCreateWithData(
				data,
				UTType.png.identifier as CFString,
				1,
				nil
			)
		else {
			return nil
		}
		CGImageDestinationAddImage(dest, image, nil)
		guard CGImageDestinationFinalize(dest) else {
			return nil
		}
		return data as Data
	}
}

/// SwiftUI view that renders cached icons synchronously and hydrates uncached
/// filesystem icons asynchronously without blocking `body`.
struct CachedIconImage: View {
	let iconKey: String
	let size: CGFloat

	@State private var loaded: (key: String, image: NSImage)?

	var body: some View {
		let resolved =
			IconCache.shared.cachedIcon(forKey: iconKey)
			?? (loaded?.key == iconKey ? loaded?.image : nil)
			?? IconCache.shared.placeholderIcon(forKey: iconKey)

		Image(nsImage: resolved)
			.resizable()
			.interpolation(.high)
			.aspectRatio(contentMode: .fit)
			.frame(width: size, height: size)
			.task(id: iconKey) {
				guard IconCache.shared.cachedIcon(forKey: iconKey) == nil else { return }
				let image = await IconCache.shared.loadIcon(forKey: iconKey)
				guard !Task.isCancelled else { return }
				loaded = (iconKey, image)
			}
	}
}

extension String {
	fileprivate func stripPrefix(_ prefix: String) -> String? {
		guard hasPrefix(prefix) else { return nil }
		return String(dropFirst(prefix.count))
	}
}
