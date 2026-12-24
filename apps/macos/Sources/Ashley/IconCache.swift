import AppKit
import CryptoKit
import Foundation

/// Resolves opaque `icon_key` strings emitted by `ashley-core` into native
/// `NSImage` assets backed by an in-memory `NSCache` and an on-disk PNG cache.
@MainActor
final class IconCache {
	static let shared = IconCache()

	private let memoryCache = NSCache<NSString, NSImage>()
	private var cachedVolumeKeys: Set<String> = []
	private let diskCacheDirectory: URL
	private let targetPixelSize: CGFloat = 64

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

	/// Returns an icon for `key` (`app:<path>`, `file:<path>`, `volume:<path>`,
	/// `pid:<pid>`, or `symbol:<name>`).
	func icon(forKey key: String) -> NSImage {
		if let cached = memoryCache.object(forKey: key as NSString) {
			return cached
		}

		let image = loadImage(forKey: key)
		memoryCache.setObject(image, forKey: key as NSString)
		if key.hasPrefix("volume:") {
			cachedVolumeKeys.insert(key)
		}
		return image
	}

	/// Clears cached volume icons when removable disks mount, unmount, or rename.
	func invalidateVolumes() {
		for key in cachedVolumeKeys {
			memoryCache.removeObject(forKey: key as NSString)
		}
		cachedVolumeKeys.removeAll(keepingCapacity: true)
	}

	/// Clears the in-memory cache while preserving on-disk PNG thumbnails.
	func clearMemory() {
		memoryCache.removeAllObjects()
		cachedVolumeKeys.removeAll(keepingCapacity: true)
	}

	private func loadImage(forKey key: String) -> NSImage {
		if let symbolName = key.stripPrefix("symbol:") {
			return NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)
				?? fallbackIcon()
		}

		if let pidText = key.stripPrefix("pid:"), let pid = Int32(pidText) {
			if let appIcon = NSRunningApplication(processIdentifier: pid)?.icon {
				return appIcon
			}
			return fallbackIcon()
		}

		if let path = key.stripPrefix("volume:") {
			guard FileManager.default.fileExists(atPath: path) else {
				return NSImage(systemSymbolName: "externaldrive", accessibilityDescription: nil)
					?? fallbackIcon()
			}
			let raw = NSWorkspace.shared.icon(forFile: path)
			return renderThumbnail(
				raw,
				size: NSSize(width: targetPixelSize, height: targetPixelSize)
			)
		}

		if let path = key.stripPrefix("app:") ?? key.stripPrefix("file:") {
			return loadFileIcon(path: path)
		}

		return fallbackIcon()
	}

	private func loadFileIcon(path: String) -> NSImage {
		let cacheURL = diskCacheURL(forPath: path)
		if let diskData = try? Data(contentsOf: cacheURL), let image = NSImage(data: diskData) {
			return image
		}

		let raw = NSWorkspace.shared.icon(forFile: path)
		let resized = renderThumbnail(
			raw,
			size: NSSize(width: targetPixelSize, height: targetPixelSize)
		)
		if let pngData = pngRepresentation(of: resized) {
			try? pngData.write(to: cacheURL, options: .atomic)
		}
		return resized
	}

	private func diskCacheURL(forPath path: String) -> URL {
		let mtime =
			(try? FileManager.default.attributesOfItem(atPath: path)[.modificationDate] as? Date)?
			.timeIntervalSince1970 ?? 0
		let fingerprint = "\(path)#\(Int64(mtime))"
		let digest = SHA256.hash(data: Data(fingerprint.utf8))
		let hex = digest.map { String(format: "%02x", $0) }.joined()
		return diskCacheDirectory.appendingPathComponent("\(hex).png")
	}

	private func renderThumbnail(_ source: NSImage, size: NSSize) -> NSImage {
		let image = NSImage(size: size)
		image.lockFocus()
		NSGraphicsContext.current?.imageInterpolation = .high
		source.draw(
			in: NSRect(origin: .zero, size: size),
			from: .zero,
			operation: .copy,
			fraction: 1.0
		)
		image.unlockFocus()
		return image
	}

	private func pngRepresentation(of image: NSImage) -> Data? {
		guard let tiff = image.tiffRepresentation,
			let bitmap = NSBitmapImageRep(data: tiff)
		else {
			return nil
		}
		return bitmap.representation(using: .png, properties: [:])
	}

	private func fallbackIcon() -> NSImage {
		NSImage(systemSymbolName: "app", accessibilityDescription: nil) ?? NSImage()
	}
}

extension String {
	fileprivate func stripPrefix(_ prefix: String) -> String? {
		guard hasPrefix(prefix) else { return nil }
		return String(dropFirst(prefix.count))
	}
}
