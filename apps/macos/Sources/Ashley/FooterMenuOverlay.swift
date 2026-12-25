import AppKit
import AshleyBridge
import Observation
import SwiftUI

/// Menu items displayed in the bottom-left footer app menu panel.
enum FooterMenuItem: Int, CaseIterable, Identifiable {
	case settings
	case about
	case quit
	#if DEBUG
		case restartToRelease
	#endif

	var id: Int { rawValue }

	var title: String {
		switch self {
		case .settings: return "Settings"
		case .about: return "About"
		case .quit: return "Quit Ashley"
		#if DEBUG
			case .restartToRelease: return "Restart to Release"
		#endif
		}
	}

	var symbolName: String {
		switch self {
		case .settings: return "gearshape"
		case .about: return "info.circle"
		case .quit: return "power"
		#if DEBUG
			case .restartToRelease: return "arrow.clockwise"
		#endif
		}
	}

	var shortcut: String? {
		switch self {
		case .settings: return "⌘,"
		case .about, .quit: return nil
		#if DEBUG
			case .restartToRelease: return nil
		#endif
		}
	}

	var iconColor: Color {
		switch self {
		case .settings, .about: return PanelPalette.icon
		case .quit: return .red
		#if DEBUG
			case .restartToRelease: return .orange
		#endif
		}
	}

	var titleColor: Color {
		switch self {
		case .settings, .about: return .primary
		case .quit: return .red
		#if DEBUG
			case .restartToRelease: return .orange
		#endif
		}
	}
}

#if DEBUG
	/// Locates an installed `com.balthild.ashley` app bundle at a different path
	/// from the running Debug process so developers can quickly switch back to Release.
	enum ReleaseAppLocator {
		private static let bundleIdentifier = "com.balthild.ashley"

		static func installedReleaseURL() -> URL? {
			let fileManager = FileManager.default
			let selfURL = normalizedURL(Bundle.main.bundleURL)
			let homeApplications = fileManager.homeDirectoryForCurrentUser
				.appendingPathComponent("Applications", isDirectory: true)
				.standardizedFileURL
				.resolvingSymlinksInPath()
			let systemApplications = URL(fileURLWithPath: "/Applications", isDirectory: true)
				.standardizedFileURL
				.resolvingSymlinksInPath()

			var seenPaths = Set<String>()
			var candidates: [URL] = []

			func appendIfValid(_ rawURL: URL) {
				let resolved = normalizedURL(rawURL)
				let path = resolved.path
				guard path != selfURL.path, seenPaths.insert(path).inserted else { return }
				guard !isInTrash(resolved, fileManager: fileManager) else { return }
				guard fileManager.fileExists(atPath: path) else { return }
				guard Bundle(url: resolved)?.bundleIdentifier == bundleIdentifier else { return }
				candidates.append(resolved)
			}

			// Prefer standard install locations even before LaunchServices finishes indexing them.
			appendIfValid(systemApplications.appendingPathComponent("Ashley.app", isDirectory: true))
			appendIfValid(homeApplications.appendingPathComponent("Ashley.app", isDirectory: true))

			for registeredURL in NSWorkspace.shared.urlsForApplications(
				withBundleIdentifier: bundleIdentifier
			) {
				appendIfValid(registeredURL)
			}

			return candidates.first {
				isUnder($0, directory: systemApplications) || isUnder($0, directory: homeApplications)
			} ?? candidates.first
		}

		private static func normalizedURL(_ url: URL) -> URL {
			url.standardizedFileURL.resolvingSymlinksInPath()
		}

		private static func isUnder(_ url: URL, directory: URL) -> Bool {
			let prefix = directory.path.hasSuffix("/") ? directory.path : directory.path + "/"
			return url.path.hasPrefix(prefix)
		}

		private static func isInTrash(_ url: URL, fileManager: FileManager) -> Bool {
			if let trashURL = try? fileManager.url(
				for: .trashDirectory,
				in: .userDomainMask,
				appropriateFor: url,
				create: false
			) {
				if isUnder(url, directory: normalizedURL(trashURL)) {
					return true
				}
			}
			return url.pathComponents.contains(".Trash")
		}
	}
#endif

@MainActor
@Observable
final class FooterMenuState {
	var selectedItem: FooterMenuItem?
	private(set) var presentationID: UInt64 = 0
	#if DEBUG
		var releaseAppURL: URL?
	#endif

	var visibleItems: [FooterMenuItem] {
		#if DEBUG
			if releaseAppURL != nil {
				return [.settings, .about, .quit, .restartToRelease]
			}
		#endif
		return [.settings, .about, .quit]
	}

	func reset() {
		selectedItem = nil
		presentationID &+= 1
	}

	func moveSelection(delta: Int) {
		let items = visibleItems
		guard !items.isEmpty else { return }
		guard let current = selectedItem, let index = items.firstIndex(of: current) else {
			selectedItem = delta >= 0 ? items.first : items.last
			return
		}
		let nextIndex = (index + delta + items.count) % items.count
		selectedItem = items[nextIndex]
	}
}

/// Child `NSPanel` hosting the bottom-left footer app menu outside `LauncherPanel`,
/// matching `ActionMenuPanel`'s material, shadow, and non-activating floating behavior.
@MainActor
final class FooterMenuPanel: NSPanel {
	static let menuWidth: CGFloat = 196
	private static let leadingInset: CGFloat = 6
	private static let bottomInset: CGFloat = LauncherPanel.footerBarHeight + 1 + 6
	private static let estimatedHeight: CGFloat = 113

	private let menuState = FooterMenuState()
	private let onSelectItem: (FooterMenuItem) -> Void
	private weak var anchorParent: LauncherPanel?
	private var measuredHeight: CGFloat?
	private var pendingAsyncResizeHeight: CGFloat?

	init(onSelectItem: @escaping (FooterMenuItem) -> Void) {
		self.onSelectItem = onSelectItem
		let initialSize = NSSize(width: Self.menuWidth, height: Self.estimatedHeight)
		let contentRect = NSRect(origin: .zero, size: initialSize)

		super.init(
			contentRect: contentRect,
			styleMask: [.titled, .fullSizeContentView, .nonactivatingPanel],
			backing: .buffered,
			defer: false
		)

		isFloatingPanel = true
		level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.mainMenuWindow)) + 1)
		collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary, .stationary]
		titlebarAppearsTransparent = true
		titleVisibility = .hidden
		for button in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton] {
			standardWindowButton(button)?.isHidden = true
		}
		hasShadow = true
		isMovableByWindowBackground = false
		canHide = false
		hidesOnDeactivate = false
		isReleasedWhenClosed = false

		let hostingView = NSHostingView(
			rootView: FooterMenuOverlay(
				state: menuState,
				onTriggerItem: { [weak self] item in
					self?.onSelectItem(item)
				},
				onHeightChange: { [weak self] height in
					self?.updateMeasuredHeight(height)
				}
			)
		)
		hostingView.safeAreaRegions = []
		hostingView.sizingOptions = []

		if #available(macOS 26.0, *) {
			isOpaque = false
			backgroundColor = .clear
			let glassView = NSGlassEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			glassView.contentView = hostingView
			contentView = glassView
		} else {
			isOpaque = true
			backgroundColor = .windowBackgroundColor

			let visualEffect = NSVisualEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			visualEffect.material = .popover
			visualEffect.blendingMode = .behindWindow
			visualEffect.state = .active

			hostingView.frame = visualEffect.bounds
			hostingView.autoresizingMask = [.width, .height]
			visualEffect.addSubview(hostingView)

			contentView = visualEffect
		}
	}

	override var canBecomeKey: Bool { true }

	/// Presents the floating menu anchored to the bottom-left of `parent`, above the footer bar.
	func present(attachedTo parent: LauncherPanel) {
		anchorParent = parent
		#if DEBUG
			let nextReleaseURL = ReleaseAppLocator.installedReleaseURL()
			if (menuState.releaseAppURL == nil) != (nextReleaseURL == nil) {
				measuredHeight = nil
			}
			menuState.releaseAppURL = nextReleaseURL
		#endif
		menuState.reset()
		pendingAsyncResizeHeight = nil
		applyAnchoredFrame(relativeTo: parent, height: resolvedHeight())

		let wasVisible = isVisible
		if self.parent !== parent {
			parent.addChildWindow(self, ordered: .above)
		}
		if !wasVisible || !isKeyWindow {
			makeKeyAndOrderFront(nil)
		}
	}

	/// Re-anchors the menu when the parent panel resizes while the menu is open.
	func reposition(relativeTo parent: LauncherPanel) {
		guard isVisible else { return }
		anchorParent = parent
		applyAnchoredFrame(relativeTo: parent, height: resolvedHeight())
	}

	/// Detaches and hides the floating footer menu panel.
	func dismiss(from parent: LauncherPanel) {
		pendingAsyncResizeHeight = nil
		menuState.reset()
		if self.parent === parent {
			parent.removeChildWindow(self)
		}
		if isVisible {
			orderOut(nil)
		}
	}

	/// Moves keyboard selection within the open footer menu.
	func navigate(delta: Int) {
		menuState.moveSelection(delta: delta)
	}

	/// Activates the currently highlighted menu item, if any.
	func confirmSelection() {
		guard let selected = menuState.selectedItem else { return }
		onSelectItem(selected)
	}

	private func updateMeasuredHeight(_ height: CGFloat) {
		guard measuredHeight != height else { return }
		measuredHeight = height

		let targetHeight = resolvedHeight()
		guard abs(frame.height - targetHeight) > 0.5 else {
			pendingAsyncResizeHeight = nil
			return
		}
		let shouldSchedule = pendingAsyncResizeHeight == nil
		pendingAsyncResizeHeight = targetHeight
		guard shouldSchedule else { return }
		DispatchQueue.main.async { [weak self] in
			guard let self, let height = self.pendingAsyncResizeHeight else { return }
			self.pendingAsyncResizeHeight = nil
			guard self.isVisible, let parent = self.anchorParent else { return }
			self.applyAnchoredFrame(relativeTo: parent, height: height)
		}
	}

	private func resolvedHeight() -> CGFloat {
		#if DEBUG
			let fallbackHeight: CGFloat = menuState.releaseAppURL != nil ? 143 : Self.estimatedHeight
		#else
			let fallbackHeight: CGFloat = Self.estimatedHeight
		#endif
		return ceil(measuredHeight ?? fallbackHeight)
	}

	private func applyAnchoredFrame(relativeTo parent: LauncherPanel, height: CGFloat) {
		let parentFrame = parent.frame
		let size = NSSize(width: Self.menuWidth, height: height)
		var x = round(parentFrame.minX + Self.leadingInset)
		var y = round(parentFrame.minY + Self.bottomInset)

		if let visibleFrame = parent.screen?.visibleFrame {
			x = min(max(x, visibleFrame.minX), visibleFrame.maxX - size.width)
			if y + size.height > visibleFrame.maxY {
				y = max(visibleFrame.minY, visibleFrame.maxY - size.height)
			}
		}

		let nextFrame = NSRect(origin: NSPoint(x: x, y: y), size: size)
		if frame != nextFrame {
			setFrame(nextFrame, display: true)
		}
	}
}

/// Floating app menu overlay anchored to the bottom-left footer button.
struct FooterMenuOverlay: View {
	let state: FooterMenuState
	let onTriggerItem: (FooterMenuItem) -> Void
	let onHeightChange: (CGFloat) -> Void

	@State private var hoveredItem: FooterMenuItem?

	var body: some View {
		VStack(spacing: 2) {
			menuRow(.settings)
			menuRow(.about)

			Rectangle()
				.fill(PanelPalette.divider)
				.frame(height: 1)
				.padding(.horizontal, 6)
				.padding(.vertical, 3)

			menuRow(.quit)

			#if DEBUG
				if state.releaseAppURL != nil {
					menuRow(.restartToRelease)
				}
			#endif
		}
		.padding(6)
		.frame(maxWidth: .infinity, alignment: .top)
		.background(PanelPalette.backdropFill)
		.onGeometryChange(for: CGFloat.self) { proxy in
			ceil(proxy.size.height)
		} action: { height in
			onHeightChange(height)
		}
		.onChange(of: state.presentationID) { _, _ in
			hoveredItem = nil
		}
	}

	private func menuRow(_ item: FooterMenuItem) -> some View {
		let isSelected = state.selectedItem == item
		let isHovered = hoveredItem == item

		return HStack(spacing: 8) {
			Image(systemName: item.symbolName)
				.font(.system(size: 13, weight: .medium))
				.foregroundStyle(item.iconColor)
				.frame(width: 16, alignment: .center)

			Text(item.title)
				.font(.system(size: 13, weight: isSelected ? .medium : .regular))
				.foregroundStyle(item.titleColor)
				.lineLimit(1)

			Spacer(minLength: 12)

			if let shortcut = item.shortcut {
				Text(shortcut)
					.font(.system(size: 11, weight: .medium, design: .monospaced))
					.foregroundStyle(PanelPalette.secondaryText)
			}
		}
		.padding(.horizontal, 10)
		.padding(.vertical, 6)
		.background(
			RoundedRectangle(cornerRadius: 6, style: .continuous)
				.fill(
					isSelected
						? PanelPalette.selectionFill
						: (isHovered ? PanelPalette.hoverFill : Color.clear)
				)
		)
		.contentShape(Rectangle())
		.onHover { hovering in
			if hovering {
				hoveredItem = item
			} else if hoveredItem == item {
				hoveredItem = nil
			}
		}
		.onTapGesture {
			onTriggerItem(item)
		}
	}
}
